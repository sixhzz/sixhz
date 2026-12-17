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
 * Keeps the app running while music of the PC is copied to the phone, also with the screen off. The
 * copies themselves are made in Rust: this only shows how far they are.
 */
public class DownloadService extends Service {
    private static final String CHANNEL = "downloads";
    private static final int ID = 2;

    private static DownloadService running;
    /** The title of what is copied; null when nothing is. */
    private static String title;
    private static int done;
    private static int all;

    private PowerManager.WakeLock awake;
    private WifiManager.WifiLock wifi;

    /** Called on the main thread. A null title ends it. */
    static void show(Context context, String what, int copied, int of) {
        title = what;
        done = copied;
        all = of;
        if (what == null) {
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

    @Override
    @SuppressWarnings("deprecation")
    public void onCreate() {
        super.onCreate();
        running = this;
        NotificationChannel channel = new NotificationChannel(
            CHANNEL, "Músicas do PC", NotificationManager.IMPORTANCE_LOW);
        channel.setDescription("As músicas que estão sendo baixadas do PC");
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
        if (title == null) {
            end();
        }
        return START_NOT_STICKY;
    }

    private void update() {
        getSystemService(NotificationManager.class).notify(ID, notification());
    }

    private Notification notification() {
        Intent open = new Intent(this, MainActivity.class)
            .setFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP);
        return new Notification.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.ic_stat)
            .setContentTitle("Baixando do PC: " + Math.min(done + 1, all) + " de " + all)
            .setContentText(title == null ? "" : title)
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
