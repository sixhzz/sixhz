package app.sixhz;

import android.app.Activity;
import android.content.ActivityNotFoundException;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.graphics.Insets;
import android.net.Uri;
import android.os.Build;
import android.os.Environment;
import android.os.Handler;
import android.os.Looper;
import android.provider.Settings;
import android.view.View;
import android.view.Window;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.inputmethod.InputMethodManager;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.net.Inet4Address;
import java.net.InetAddress;
import java.net.NetworkInterface;
import java.net.SocketException;
import java.util.Collections;

/**
 * What the Rust part of the app calls, and what it is called by. Rust runs on threads of its own,
 * so everything that touches Android is posted to the main thread.
 */
public final class Bridge {
    /** The permissions, as bridge.rs numbers them. */
    static final int MUSIC = 0;
    static final int NOTIFICATIONS = 1;
    static final int BLUETOOTH = 2;
    static final int FILES = 3;

    /** The commands for the player, as bridge.rs numbers them. */
    static final int PLAY = 1;
    static final int PAUSE = 2;
    static final int TOGGLE = 3;
    static final int NEXT = 4;
    static final int PREVIOUS = 5;
    static final int SEEK = 6;

    static volatile MainActivity activity;
    /** Outlives the activity, for the service. */
    static volatile Context app;
    /** What the bars of the system and the keyboard cover: left, top, right, bottom, in pixels. */
    static volatile int[] covered = new int[4];

    private static final Handler MAIN = new Handler(Looper.getMainLooper());

    private Bridge() {}

    static {
        // NativeActivity loads it too, but the service may begin without the activity.
        System.loadLibrary("sixhz");
    }

    private static boolean started;

    static native void nativeInit();

    /** Makes the player without screens, with everything the listener chose. */
    private static native void begin(String folder);

    /** The rows in `id` for a car, five texts each: id, title, detail, cover and "1" if it opens. */
    static native String[] children(String id);

    /** Plays such a row, or what was asked for aloud. */
    static native void playRow(String id, boolean spoken);

    /** The cover of a track of the library; empty without one. */
    static native byte[] coverOf(String id);

    /** Called by the activity and by the service, whichever comes first. */
    static synchronized void start(Context context) {
        if (started) {
            return;
        }
        started = true;
        app = context.getApplicationContext();
        nativeInit();
        Outputs.watch(app, MAIN);
        Codec.start(app);
        Usb.start(app);
    }

    /** The service: for a widget, headphones or a car the app may have no screens yet. */
    static void startBehind(Context context) {
        start(context);
        begin(context.getFilesDir().getPath());
    }

    static native void command(int code, long at);

    static native void answered();

    /** An output of Android came or went. */
    static native void outputsChanged();

    /** The app came on screen, or left it. */
    static native void shown(boolean visible);

    /** The text of an equalizer profile; null when it could not be read. */
    static native void profile(String name, String text);

    /** The listener let the app change its files, or not. See Files. */
    static native void granted(int what, boolean yes);

    /** A JPEG or a PNG for a cover; empty when it could not be read. */
    static native void picture(byte[] image);

    /** A file the listener chose, with its name; empty when it could not be read. */
    static native void file(String name, byte[] bytes);

    private static String permission(int what) {
        if (what == MUSIC) {
            return Build.VERSION.SDK_INT >= 33
                ? "android.permission.READ_MEDIA_AUDIO"
                : "android.permission.READ_EXTERNAL_STORAGE";
        }
        if (what == NOTIFICATIONS && Build.VERSION.SDK_INT >= 33) {
            return "android.permission.POST_NOTIFICATIONS";
        }
        if (what == BLUETOOTH && Build.VERSION.SDK_INT >= 31) {
            return "android.permission.BLUETOOTH_CONNECT";
        }
        return null;
    }

    static boolean has(int what) {
        if (what == FILES) {
            return Build.VERSION.SDK_INT < 30 || Environment.isExternalStorageManager();
        }
        Context context = app;
        String name = permission(what);
        if (name == null) {
            return true;
        }
        return context != null
            && context.checkSelfPermission(name) == PackageManager.PERMISSION_GRANTED;
    }

    /** The page of the settings of Android where the listener lets the app see every file. */
    private static void askFiles(MainActivity a) {
        try {
            a.startActivityForResult(
                new Intent(
                    Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION,
                    Uri.parse("package:" + a.getPackageName())),
                1 + FILES);
        } catch (ActivityNotFoundException notHere) {
            // This phone has no such page.
        }
    }

    static void ask(int what) {
        String name = permission(what);
        MainActivity a = activity;
        if (what == FILES && Build.VERSION.SDK_INT >= 30 && a != null) {
            MAIN.post(() -> askFiles(a));
            return;
        }
        if (name != null && a != null) {
            MAIN.post(() -> a.requestPermissions(new String[] {name}, 1 + what));
        }
    }

    static int sdk() {
        return Build.VERSION.SDK_INT;
    }

    static int[] insets() {
        return covered;
    }

    /** Keeps what the bars and the keyboard cover, as the window learns it. */
    @SuppressWarnings("deprecation")
    static void cover(WindowInsets insets) {
        if (Build.VERSION.SDK_INT >= 30) {
            int types = WindowInsets.Type.systemBars()
                | WindowInsets.Type.displayCutout()
                | WindowInsets.Type.ime();
            Insets i = insets.getInsets(types);
            covered = new int[] {i.left, i.top, i.right, i.bottom};
        } else {
            covered = new int[] {
                insets.getSystemWindowInsetLeft(),
                insets.getSystemWindowInsetTop(),
                insets.getSystemWindowInsetRight(),
                insets.getSystemWindowInsetBottom(),
            };
        }
    }

    /** How much larger than usual the listener wants the text of Android. */
    static float fontScale() {
        Context context = app;
        return context == null ? 1f : context.getResources().getConfiguration().fontScale;
    }

    static String outputs() {
        Context context = app;
        return context == null ? "" : Outputs.list(context);
    }

    static int mixerRate() {
        Context context = app;
        return context == null ? 0 : Outputs.mixerRate(context);
    }

    static float volume() {
        Context context = app;
        return context == null ? 0 : Outputs.volume(context);
    }

    /** See Outputs.limit(). */
    static void limit(int most) {
        Context context = app;
        if (context != null) {
            Outputs.limit(context, MAIN, most);
        }
    }

    /** See Codec.read(). */
    static String codec() {
        Context context = app;
        return context == null ? "" : Codec.read(context);
    }

    static void linkCodec() {
        Codec.link();
    }

    static void chooseProfile() {
        MainActivity a = activity;
        if (a != null) {
            MAIN.post(() -> Profiles.choose(a));
        }
    }

    static void pasteProfile() {
        MainActivity a = activity;
        if (a != null) {
            MAIN.post(() -> Profiles.paste(a));
        }
    }

    static void askFiles(int what, String[] paths) {
        MainActivity a = activity;
        if (a != null) {
            MAIN.post(() -> Files.ask(a, what, paths));
        }
    }

    static boolean putFile(String path, String from) {
        Context context = app;
        return context != null && Files.put(context, path, from);
    }

    static void chooseFile() {
        MainActivity a = activity;
        if (a != null) {
            MAIN.post(() -> Files.chooseFile(a));
        }
    }

    static void choosePicture() {
        MainActivity a = activity;
        if (a != null) {
            MAIN.post(() -> Files.choosePicture(a));
        }
    }

    static byte[] http(String method, String address, String[] headers, byte[] body,
                       int seconds) {
        return Http.send(method, address, headers, body, seconds);
    }

    static String tlsOpen(String host, int port) {
        return Tls.open(host, port);
    }

    static byte[] tlsRead(int id) {
        return Tls.read(id);
    }

    static boolean tlsWrite(int id, byte[] bytes) {
        return Tls.write(id, bytes);
    }

    static void tlsClose(int id) {
        Tls.close(id);
    }

    /** See Vault. Empty without one. */
    static String secret(String name) {
        Context context = app;
        String text = context == null ? null : Vault.load(context, name);
        return text == null ? "" : text;
    }

    /** Keeps a secret, or forgets it when text is null. */
    static boolean keepSecret(String name, String text) {
        Context context = app;
        if (context == null) {
            return false;
        }
        return text == null
            ? Vault.clear(context, name)
            : Vault.save(context, name, text);
    }

    /** Dark icons on the bars for a light theme, light ones for a dark theme. */
    @SuppressWarnings("deprecation")
    static void bars(boolean light) {
        MainActivity a = activity;
        if (a == null) {
            return;
        }
        MAIN.post(() -> {
            Window window = a.getWindow();
            if (Build.VERSION.SDK_INT >= 30) {
                int both = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS
                    | WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS;
                window.getInsetsController().setSystemBarsAppearance(light ? both : 0, both);
            } else {
                View decor = window.getDecorView();
                int flags = decor.getSystemUiVisibility();
                int both = View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR
                    | View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR;
                decor.setSystemUiVisibility(light ? flags | both : flags & ~both);
            }
        });
    }

    /** Also asked for by the window system when a text field gets the focus; twice is harmless. */
    static void keyboard(boolean show) {
        MainActivity a = activity;
        if (a == null) {
            return;
        }
        MAIN.post(() -> {
            InputMethodManager keys =
                (InputMethodManager) a.getSystemService(Context.INPUT_METHOD_SERVICE);
            View decor = a.getWindow().getDecorView();
            if (show) {
                keys.showSoftInput(decor, 0);
            } else {
                keys.hideSoftInputFromWindow(decor.getWindowToken(), 0);
            }
        });
    }

    /** The folder of the app on the shared storage; empty when there is none. */
    static String ownFolder() {
        Context context = app;
        File folder = context == null
            ? null
            : context.getExternalFilesDir(Environment.DIRECTORY_MUSIC);
        return folder == null ? "" : folder.getPath();
    }

    /** See DownloadService. */
    static void downloading(int what, String title, int done, int all) {
        Context context = app;
        if (context != null) {
            MAIN.post(() -> DownloadService.show(context, what, title, done, all));
        }
    }

    /** The copied text; empty when there is none. */
    static String clipboard() {
        Context context = app;
        ClipData clip = context == null
            ? null
            : context.getSystemService(ClipboardManager.class).getPrimaryClip();
        if (clip == null || clip.getItemCount() == 0) {
            return "";
        }
        CharSequence text = clip.getItemAt(0).coerceToText(context);
        return text == null ? "" : text.toString();
    }

    /** The address in the Wi-Fi, the cable or the network this phone makes; empty without one. */
    static String wifiAddress() {
        try {
            for (NetworkInterface card : Collections.list(NetworkInterface.getNetworkInterfaces())) {
                // Not the mobile network, nor a VPN: nobody near would reach those.
                if (!card.isUp() || !card.getName().matches("(wlan|swlan|ap|softap|eth|rndis).*")) {
                    continue;
                }
                for (InetAddress address : Collections.list(card.getInetAddresses())) {
                    if (address instanceof Inet4Address && address.isSiteLocalAddress()) {
                        return address.getHostAddress();
                    }
                }
            }
        } catch (SocketException | RuntimeException unknown) {
            return "";
        }
        return "";
    }

    static void openUrl(String address) {
        MainActivity a = activity;
        if (a != null) {
            MAIN.post(() -> {
                try {
                    a.startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse(address)));
                } catch (ActivityNotFoundException noBrowser) {
                    // There is nothing to open it with.
                }
            });
        }
    }

    private static int shared;

    /** Lets the listener choose an app for the card, a PNG. */
    static void share(byte[] png) {
        MainActivity a = activity;
        if (a == null) {
            return;
        }
        try (FileOutputStream out = new FileOutputStream(Pictures.freshCard(a))) {
            out.write(png);
        } catch (IOException full) {
            return;
        }
        MAIN.post(() -> {
            shared++;
            Uri card = Pictures.card(shared);
            Intent send = new Intent(Intent.ACTION_SEND)
                .setType("image/png")
                .putExtra(Intent.EXTRA_STREAM, card)
                .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
            // The permission goes with this one, also through the list of apps.
            send.setClipData(ClipData.newRawUri("", card));
            a.startActivity(Intent.createChooser(send, "Compartilhar o card"));
        });
    }

    static void home() {
        Activity a = activity;
        if (a != null) {
            MAIN.post(() -> a.moveTaskToBack(true));
        }
    }

    /** What plays, for the notification and the lock screen. `cover` is null when unchanged. */
    static void show(long uid, String title, String artist, String album, long duration,
                     long position, boolean playing, byte[] cover) {
        Context context = app;
        if (context == null) {
            return;
        }
        MAIN.post(() -> PlaybackService.show(
            context, uid, title, artist, album, duration, position, playing, cover));
    }

    /** Nothing is in the queue any more. */
    static void hide() {
        MAIN.post(PlaybackService::hide);
    }
}
