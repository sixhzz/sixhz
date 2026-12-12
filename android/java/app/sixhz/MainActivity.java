package app.sixhz;

import android.app.NativeActivity;
import android.content.Intent;
import android.graphics.Color;
import android.os.Build;
import android.os.Bundle;
import android.view.View;
import android.view.Window;
import android.view.WindowManager;

/**
 * The screens are drawn by Rust in the window of a NativeActivity. This class only loads the
 * library so that Java can call into it, draws under the bars of the system, and answers the back
 * button and the permissions.
 */
public class MainActivity extends NativeActivity {
    static {
        // NativeActivity loads it too, but without this the methods of Bridge are not found.
        System.loadLibrary("sixhz");
    }

    @Override
    @SuppressWarnings("deprecation")
    protected void onCreate(Bundle saved) {
        Bridge.activity = this;
        Bridge.app = getApplicationContext();
        Bridge.nativeInit();
        Bridge.watchOutputs(Bridge.app);
        super.onCreate(saved);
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
        if (request != Profiles.REQUEST) {
            super.onActivityResult(request, result, data);
        } else if (result == RESULT_OK && data != null && data.getData() != null) {
            Profiles.chosen(this, data.getData());
        }
    }

    @Override
    public void onRequestPermissionsResult(int code, String[] names, int[] results) {
        Bridge.answered();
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
