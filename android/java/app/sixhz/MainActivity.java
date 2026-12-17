package app.sixhz;

import android.app.NativeActivity;
import android.app.SearchManager;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.graphics.Color;
import android.os.Build;
import android.os.Bundle;
import android.provider.MediaStore;
import android.view.KeyEvent;
import android.view.View;
import android.view.Window;
import android.view.WindowManager;

/**
 * The screens are drawn by Rust in the window of a NativeActivity. This class only loads the
 * library so that Java can call into it, draws under the bars of the system, and answers the back
 * button and the permissions.
 */
public class MainActivity extends NativeActivity {
    private static final String SPOKEN = MediaStore.INTENT_ACTION_MEDIA_PLAY_FROM_SEARCH;

    static {
        // NativeActivity loads it too, but without this the methods of Bridge are not found.
        System.loadLibrary("sixhz");
    }

    @Override
    @SuppressWarnings("deprecation")
    protected void onCreate(Bundle saved) {
        Bridge.activity = this;
        Bridge.start(this);
        super.onCreate(saved);
        asked(getIntent());
        Window window = getWindow();
        window.setStatusBarColor(Color.TRANSPARENT);
        window.setNavigationBarColor(Color.TRANSPARENT);
        View decor = window.getDecorView();
        if (Build.VERSION.SDK_INT >= 30) {
            window.setDecorFitsSystemWindows(false);
        } else {
            decor.setSystemUiVisibility(View.SYSTEM_UI_FLAG_LAYOUT_STABLE
                | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION);
        }
        if (Build.VERSION.SDK_INT >= 28) {
            window.getAttributes().layoutInDisplayCutoutMode =
                WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES;
        }
        decor.setOnApplyWindowInsetsListener((view, insets) -> {
            Bridge.cover(insets);
            return view.onApplyWindowInsets(insets);
        });
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        asked(intent);
    }

    /** "Toque … no sixhz", said to the assistant of Android. */
    private static void asked(Intent intent) {
        if (intent != null && SPOKEN.equals(intent.getAction())) {
            String words = intent.getStringExtra(SearchManager.QUERY);
            Bridge.playRow(words == null ? "" : words, true);
            // Not again when the activity is made once more.
            intent.setAction(Intent.ACTION_MAIN);
        }
    }

    @Override
    protected void onStart() {
        super.onStart();
        Bridge.shown(true);
    }

    @Override
    protected void onStop() {
        Bridge.shown(false);
        super.onStop();
    }

    /** The document picker answered; nothing when the listener left it without choosing. */
    @Override
    protected void onActivityResult(int request, int result, Intent data) {
        if (request == 1 + Bridge.FILES) {
            Bridge.answered();
        } else if (request == Files.WRITE || request == Files.TRASH) {
            Bridge.granted(request, result == RESULT_OK);
        } else if (request == Files.PICTURE) {
            if (result == RESULT_OK && data != null && data.getData() != null) {
                Files.chosen(Bridge.app, data.getData());
            }
        } else if (request == Files.FILE) {
            if (result == RESULT_OK && data != null && data.getData() != null) {
                Files.fileChosen(Bridge.app, data.getData());
            }
        } else if (request != Profiles.REQUEST) {
            super.onActivityResult(request, result, data);
        } else if (result == RESULT_OK && data != null && data.getData() != null) {
            Profiles.chosen(this, data.getData());
        }
    }

    @Override
    public void onRequestPermissionsResult(int code, String[] names, int[] results) {
        if (code == Files.WRITE) {
            Bridge.granted(code, results.length > 0 && results[0] == PackageManager.PERMISSION_GRANTED);
            return;
        }
        Bridge.answered();
    }

    /**
     * A DAC that is played to directly ignores the volume of the phone: the keys then change that
     * of the app. Rust leaves these keys unhandled, so they arrive here.
     */
    @Override
    public boolean dispatchKeyEvent(KeyEvent event) {
        int direction;
        switch (event.getKeyCode()) {
            case KeyEvent.KEYCODE_VOLUME_UP:
                direction = 1;
                break;
            case KeyEvent.KEYCODE_VOLUME_DOWN:
                direction = -1;
                break;
            case KeyEvent.KEYCODE_VOLUME_MUTE:
                direction = 0;
                break;
            default:
                return super.dispatchKeyEvent(event);
        }
        if (!Usb.steers()) {
            return super.dispatchKeyEvent(event);
        }
        if (event.getAction() == KeyEvent.ACTION_DOWN) {
            Usb.step(direction);
        }
        return true;
    }

    /** The app goes to the background, as music players do, and the music goes on. */
    @Override
    @SuppressWarnings("deprecation")
    public void onBackPressed() {
        moveTaskToBack(true);
    }

    @Override
    protected void onDestroy() {
        if (Bridge.activity == this) {
            Bridge.activity = null;
        }
        super.onDestroy();
    }
}
