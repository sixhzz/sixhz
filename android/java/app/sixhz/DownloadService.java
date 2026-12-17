package app.sixhz;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.net.wifi.WifiManager;
import android.os.Build;
import android.os.IBinder;
import android.os.PowerManager;

/**
 * Keeps the app running while music of the PC is copied to the phone, or files are converted, also
 * with the screen off. The work itself is done in Rust: this only shows how far it is.
 */
public class DownloadService extends Service {
    private static final String CHANNEL = "downloads";
    private static final int ID = 2;

    private static DownloadService running;
    private static final String[] NAMES = {"Baixando do PC: ", "Convertendo: "};
    /** The title of what is copied, and of what is converted; null when nothing is. */
    private static final String[] TITLES = new String[2];
    private static final int[] DONE = new int[2];
    private static final int[] ALL = new int[2];

    private PowerManager.WakeLock awake;
    private WifiManager.WifiLock wifi;

    /** Called on the main thread. A null title ends it. */
    static void show(Context context, int what, String title, int done, int all) {
        TITLES[what] = title;
        DONE[what] = done;
        ALL[what] = all;
        if (now() < 0) {
            if (running != null) {
                running.end();
            }
        } else if (running != null) {
            running.update();
        } else {
            try {
                context.startForegroundService(new Intent(context, DownloadService.class));
            } catch (RuntimeException refused) {
                // Not from the background: the copies go on while Android lets the app run.
                running = null;
            }
        }
    }

    /** Which of the two is shown, or -1. */
    private static int now() {
        return TITLES[0] != null ? 0 : TITLES[1] != null ? 1 : -1;
    }

    @Override
    @SuppressWarnings("deprecation")
    public void onCreate() {
        super.onCreate();
        running = this;
        NotificationChannel channel = new NotificationChannel(
            CHANNEL, "Músicas do PC e conversão", NotificationManager.IMPORTANCE_LOW);
        channel.setDescription("As músicas que estão sendo baixadas do PC ou convertidas");
        channel.setShowBadge(false);
        getSystemService(NotificationManager.class).createNotificationChannel(channel);
        awake = getSystemService(PowerManager.class)
            .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "sixhz:downloads");
        awake.setReferenceCounted(false);
        awake.acquire(6 * 60 * 60 * 1000L);
        WifiManager network =
            (WifiManager) getApplicationContext().getSystemService(Context.WIFI_SERVICE);
        wifi = network.createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "sixhz:downloads");
        wifi.setReferenceCounted(false);
        wifi.acquire();
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int id) {
        // Android ends the app unless this says so at once, whatever goes on.
        try {
            if (Build.VERSION.SDK_INT >= 29) {
                startForeground(ID, notification(), ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC);
            } else {
                startForeground(ID, notification());
            }
        } catch (RuntimeException refused) {
            end();
            return START_NOT_STICKY;
        }
        if (now() < 0) {
            end();
        }
        return START_NOT_STICKY;
    }

    private void update() {
        getSystemService(NotificationManager.class).notify(ID, notification());
    }

    private Notification notification() {
        int what = Math.max(now(), 0);
        int done = DONE[what];
        int all = ALL[what];
        Intent open = new Intent(this, MainActivity.class)
            .setFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP);
        return new Notification.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.ic_stat)
            .setContentTitle(NAMES[what] + Math.min(done + 1, all) + " de " + all)
            .setContentText(TITLES[what] == null ? "" : TITLES[what])
            .setContentIntent(PendingIntent.getActivity(this, 0, open,
                PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT))
            .setProgress(all, done, false)
            .setOngoing(true)
            .setShowWhen(false)
            .build();
    }

    private void end() {
        stopForeground(STOP_FOREGROUND_REMOVE);
        stopSelf();
    }

    /** Android 15 lets this run for six hours a day; what is left waits for the app. */
    @Override
    public void onTimeout(int id, int type) {
        end();
    }

    @Override
    public void onDestroy() {
        if (awake.isHeld()) {
            awake.release();
        }
        if (wifi.isHeld()) {
            wifi.release();
        }
        if (running == this) {
            running = null;
        }
        super.onDestroy();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}
