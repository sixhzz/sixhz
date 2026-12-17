package app.sixhz;

import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.hardware.usb.UsbConstants;
import android.hardware.usb.UsbDevice;
import android.hardware.usb.UsbDeviceConnection;
import android.hardware.usb.UsbInterface;
import android.hardware.usb.UsbManager;
import android.media.AudioManager;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.os.ParcelFileDescriptor;
import java.io.IOException;
import java.util.Locale;

/**
 * The USB DACs that Rust plays to by itself, without Android's mixer. This class finds them, asks
 * whether the app may use them and opens them; usb.rs does the rest.
 */
public final class Usb {
    private static final String ANSWER = "app.sixhz.USB_ANSWER";

    /** What open() gives instead of a file descriptor, as usb.rs numbers them. */
    private static final int GONE = -1;
    private static final int NOT_ALLOWED = -2;
    private static final int REFUSED = -3;

    private static final Handler MAIN = new Handler(Looper.getMainLooper());
    private static boolean started;

    private Usb() {}

    static native void init();

    /** A device came or went, or the question was answered. */
    static native void changed();

    /** True while the volume of the app is the only one, because the DAC ignores the phone's. */
    static native boolean steers();

    /** Turns the volume of the app up (1) or down (-1), or off (0). Returns it, from 0 to 100. */
    static native int step(int direction);

    static native void setVolume(int volume);

    /** Called by the activity; from then on Android tells of devices that come and go. */
    static void start(Context context) {
        if (started) {
            return;
        }
        started = true;
        init();
        BroadcastReceiver receiver = new BroadcastReceiver() {
            @Override
            public void onReceive(Context c, Intent intent) {
                changed();
            }
        };
        IntentFilter filter = new IntentFilter(ANSWER);
        filter.addAction(UsbManager.ACTION_USB_DEVICE_ATTACHED);
        filter.addAction(UsbManager.ACTION_USB_DEVICE_DETACHED);
        if (Build.VERSION.SDK_INT >= 33) {
            context.registerReceiver(receiver, filter, Context.RECEIVER_NOT_EXPORTED);
        } else {
            // Another app could send ANSWER too: it only makes this one look again.
            context.registerReceiver(receiver, filter);
        }
    }

    private static UsbManager manager() {
        Context context = Bridge.app;
        return context == null ? null : context.getSystemService(UsbManager.class);
    }

    /** An output of sound: each alternate setting counts as an interface here. */
    private static boolean plays(UsbDevice device) {
        for (int i = 0; i < device.getInterfaceCount(); i++) {
            UsbInterface one = device.getInterface(i);
            if (one.getInterfaceClass() != UsbConstants.USB_CLASS_AUDIO) {
                continue;
            }
            for (int e = 0; e < one.getEndpointCount(); e++) {
                if (one.getEndpoint(e).getType() == UsbConstants.USB_ENDPOINT_XFER_ISOC
                    && one.getEndpoint(e).getDirection() == UsbConstants.USB_DIR_OUT) {
                    return true;
                }
            }
        }
        return false;
    }

    /** One DAC a line: its numbers, whether the app may use it, its path and its name. */
    static String list() {
        UsbManager manager = manager();
        StringBuilder all = new StringBuilder();
        if (manager == null) {
            return "";
        }
        for (UsbDevice device : manager.getDeviceList().values()) {
            if (!plays(device)) {
                continue;
            }
            String name = device.getProductName();
            all.append(String.format(Locale.ROOT, "%04x:%04x\t%d\t%s\t%s\n",
                device.getVendorId(), device.getProductId(),
                manager.hasPermission(device) ? 1 : 0, device.getDeviceName(),
                name == null ? "" : name.replaceAll("\\s+", " ").trim()));
        }
        return all.toString();
    }

    private static UsbDevice find(String path) {
        UsbManager manager = manager();
        return manager == null ? null : manager.getDeviceList().get(path);
    }

    /** Asks whether the app may use the DAC. The answer comes as ANSWER. */
    static void ask(String path) {
        MAIN.post(() -> {
            UsbDevice device = find(path);
            if (device == null || manager().hasPermission(device)) {
                changed();
                return;
            }
            // Immutable: what Android would add to it is not needed, since hasPermission says
            // the same. The package makes it explicit, as targetSdk 34 wants.
            Intent answer = new Intent(ANSWER).setPackage(Bridge.app.getPackageName());
            manager().requestPermission(device, PendingIntent.getBroadcast(
                Bridge.app, 0, answer, PendingIntent.FLAG_IMMUTABLE));
        });
    }

    /** True while the listener looks at the app, so that a question does not come from nowhere. */
    static boolean watched() {
        MainActivity activity = Bridge.activity;
        return activity != null && activity.hasWindowFocus();
    }

    /** Opens the DAC. Rust gets a file descriptor of its own and closes it. */
    static int open(String path) {
        UsbDevice device = find(path);
        if (device == null) {
            return GONE;
        }
        UsbManager manager = manager();
        if (!manager.hasPermission(device)) {
            return NOT_ALLOWED;
        }
        UsbDeviceConnection connection;
        try {
            connection = manager.openDevice(device);
        } catch (RuntimeException refused) {
            return NOT_ALLOWED;
        }
        if (connection == null) {
            return REFUSED;
        }
        // The copy keeps the device open after the connection is closed.
        try (ParcelFileDescriptor copy =
                 ParcelFileDescriptor.fromFd(connection.getFileDescriptor())) {
            return copy.detachFd();
        } catch (IOException e) {
            return REFUSED;
        } finally {
            connection.close();
        }
    }

    /** The volume for the lock screen and the keys with the screen off; -1 for the phone's own. */
    static void remote(int volume) {
        MAIN.post(() -> PlaybackService.remote(volume));
    }

    /** A device of the network plays the music, and fetches it from here. */
    static void casting(boolean on) {
        MAIN.post(() -> PlaybackService.casting(on));
    }

    /**
     * The sound goes back to Android's mixer, whose volume may have been left high: it is brought
     * down to that of the app, and never up.
     */
    static void lower(int volume) {
        Context context = Bridge.app;
        if (context == null) {
            return;
        }
        AudioManager audio = context.getSystemService(AudioManager.class);
        int top = audio.getStreamMaxVolume(AudioManager.STREAM_MUSIC);
        int most = Math.max(1, top * volume / 100);
        if (audio.getStreamVolume(AudioManager.STREAM_MUSIC) > most) {
            try {
                audio.setStreamVolume(AudioManager.STREAM_MUSIC, most, AudioManager.FLAG_SHOW_UI);
            } catch (SecurityException refused) {
                // "Do not disturb" may hold the volume where it is.
            }
        }
    }
}
