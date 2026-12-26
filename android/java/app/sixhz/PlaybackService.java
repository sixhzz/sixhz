package app.sixhz;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.content.pm.ServiceInfo;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.drawable.Icon;
import android.media.AudioAttributes;
import android.media.AudioFocusRequest;
import android.media.AudioManager;
import android.media.MediaDescription;
import android.media.MediaMetadata;
import android.media.VolumeProvider;
import android.media.browse.MediaBrowser;
import android.media.session.MediaSession;
import android.media.session.PlaybackState;
import android.net.wifi.WifiManager;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.PowerManager;
import android.os.Process;
import android.os.SystemClock;
import android.service.media.MediaBrowserService;
import java.util.ArrayList;
import java.util.List;
import java.util.Set;

/**
 * Keeps the music going with the screen off: a foreground service with a media session, whose
 * notification and lock screen controls send their taps to the player in Rust. It holds the audio
 * focus, so a call or another player pauses the music, and pauses when headphones are unplugged.
 * Android Auto browses the music through it; car.rs says what there is.
 */
public class PlaybackService extends MediaBrowserService {
    /** Who may browse the music, besides the parts of Android itself. */
    private static final Set<String> CARS = Set.of(
        "app.sixhz",
        "com.google.android.projection.gearhead",
        "com.google.android.googlequicksearchbox",
        "com.google.android.carassistant",
        "com.google.android.wearable.app",
        "com.google.android.autosimulator",
        "com.android.bluetooth",
        "com.android.systemui");
    /** How long the app may take to begin without screens. */
    private static final long BEGIN = 10 * 1000;

    private static final String CHANNEL = "playing";
    private static final int ID = 1;
    /** Paused this long, the notification may be swiped away and the service ends. */
    private static final long IDLE = 10 * 60 * 1000;

    /** What plays, as Rust last said. */
    private static final class Now {
        long uid;
        String title;
        String artist;
        String album;
        long duration;
        long position;
        /** Of its own speed, 0 while paused. */
        float speed;
        boolean playing;
        Bitmap cover;
    }

    private static Now now;
    private static final long ACTIONS = PlaybackState.ACTION_PLAY | PlaybackState.ACTION_PAUSE
        | PlaybackState.ACTION_PLAY_PAUSE | PlaybackState.ACTION_SKIP_TO_NEXT
        | PlaybackState.ACTION_SKIP_TO_PREVIOUS | PlaybackState.ACTION_SEEK_TO
        | PlaybackState.ACTION_STOP | PlaybackState.ACTION_PLAY_FROM_MEDIA_ID
        | PlaybackState.ACTION_PLAY_FROM_SEARCH;

    private static PlaybackService running;
    /** The volume of the app, from 0 to 100, while it is the one that counts; otherwise -1. */
    private static int remote = -1;
    private static boolean casting;
    private WifiManager.WifiLock wifi;

    private final Handler main = new Handler(Looper.getMainLooper());
    private MediaSession session;
    private AudioManager audio;
    private AudioFocusRequest focus;
    private AudioAttributes music;
    /** Gets the volume keys while the screen is off and the sound does not go through Android. */
    private VolumeProvider volume;
    private boolean focused;
    /** The focus was lost for a moment, as to a call: the music comes back after it. */
    private boolean resume;
    private PowerManager.WakeLock awake;
    private boolean listening;
    private final Runnable idle = this::idle;
    /** Started, and not only bound by a car. */
    private boolean started;

    private final BroadcastReceiver unplugged = new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, Intent intent) {
            // A DAC played to directly is not in what Android says here: Rust sees it unplugged.
            if (AudioManager.ACTION_AUDIO_BECOMING_NOISY.equals(intent.getAction())
                && !Usb.steers()) {
                Bridge.command(Bridge.PAUSE, 0);
            }
        }
    };

    static void show(Context context, long uid, String title, String artist, String album,
                     long duration, long position, float speed, byte[] cover) {
        boolean playing = speed > 0;
        Now next = new Now();
        next.speed = speed;
        next.uid = uid;
        next.title = title;
        next.artist = artist;
        next.album = album;
        next.duration = duration;
        next.position = position;
        next.playing = playing;
        if (cover != null) {
            next.cover = BitmapFactory.decodeByteArray(cover, 0, cover.length);
        } else if (now != null && now.uid == uid) {
            next.cover = now.cover;
        }
        now = next;
        PlayerWidget.show(context, title, artist, next.cover, playing);
        if (running != null) {
            running.update();
        } else if (playing) {
            context.startForegroundService(new Intent(context, PlaybackService.class));
        }
    }

    /** See `remote`. */
    static void remote(int volume) {
        remote = volume;
        if (running != null) {
            running.followVolume();
        }
    }

    private void followVolume() {
        if (remote < 0) {
            if (volume != null) {
                volume = null;
                session.setPlaybackToLocal(music);
            }
        } else if (volume == null) {
            volume = new VolumeProvider(VolumeProvider.VOLUME_CONTROL_ABSOLUTE, 100, remote) {
                @Override
                public void onAdjustVolume(int direction) {
                    if (direction == 1 || direction == -1) {
                        setCurrentVolume(Usb.step(direction));
                    }
                }

                @Override
                public void onSetVolumeTo(int to) {
                    Usb.setVolume(to);
                    setCurrentVolume(to);
                }
            };
            session.setPlaybackToRemote(volume);
        } else if (volume.getCurrentVolume() != remote) {
            volume.setCurrentVolume(remote);
        }
    }

    /** The Wi-Fi must not slow down with the screen off while it carries the music. */
    static void casting(boolean on) {
        casting = on;
        if (running != null) {
            running.followCasting();
        }
    }

    private void followCasting() {
        if (casting && !wifi.isHeld()) {
            wifi.acquire();
        } else if (!casting && wifi.isHeld()) {
            wifi.release();
        }
    }

    static boolean isPlaying() {
        return now != null && now.playing;
    }

    static void hide() {
        now = null;
        Context context = Bridge.app;
        if (context != null) {
            PlayerWidget.show(context, null, null, null, false);
        }
        if (running != null) {
            running.end();
        }
    }

    @Override
    @SuppressWarnings("deprecation")
    public void onCreate() {
        super.onCreate();
        running = this;
        Bridge.startBehind(this);
        NotificationManager notes = getSystemService(NotificationManager.class);
        NotificationChannel channel = new NotificationChannel(
            CHANNEL, "Música tocando", NotificationManager.IMPORTANCE_LOW);
        channel.setDescription("Os controles da música que está tocando");
        channel.setShowBadge(false);
        notes.createNotificationChannel(channel);
        audio = getSystemService(AudioManager.class);
        music = new AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_MEDIA)
            .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
            .build();
        focus = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(music)
            .setOnAudioFocusChangeListener(this::focusChanged, main)
            .build();
        PowerManager power = getSystemService(PowerManager.class);
        awake = power.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "sixhz:playing");
        awake.setReferenceCounted(false);
        WifiManager network =
            (WifiManager) getApplicationContext().getSystemService(Context.WIFI_SERVICE);
        wifi = network.createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "sixhz:casting");
        wifi.setReferenceCounted(false);
        followCasting();
        session = new MediaSession(this, "sixhz");
        session.setCallback(new MediaSession.Callback() {
            @Override
            public void onPlay() {
                Bridge.command(Bridge.PLAY, 0);
            }

            @Override
            public void onPause() {
                Bridge.command(Bridge.PAUSE, 0);
            }

            @Override
            public void onStop() {
                Bridge.command(Bridge.PAUSE, 0);
            }

            @Override
            public void onSkipToNext() {
                Bridge.command(Bridge.NEXT, 0);
            }

            @Override
            public void onSkipToPrevious() {
                Bridge.command(Bridge.PREVIOUS, 0);
            }

            @Override
            public void onSeekTo(long at) {
                Bridge.command(Bridge.SEEK, at);
            }

            @Override
            public void onPlayFromMediaId(String id, Bundle extras) {
                Bridge.playRow(id, false);
            }

            @Override
            public void onPlayFromSearch(String words, Bundle extras) {
                Bridge.playRow(words == null ? "" : words, true);
            }
        });
        setSessionToken(session.getSessionToken());
        session.setPlaybackState(new PlaybackState.Builder()
            .setActions(ACTIONS)
            .setState(PlaybackState.STATE_NONE, 0, 0f)
            .build());
        Intent open = new Intent(this, MainActivity.class)
            .setFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP);
        session.setSessionActivity(PendingIntent.getActivity(
            this, 0, open, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT));
        session.setActive(true);
        followVolume();
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int id) {
        String action = intent == null ? null : intent.getAction();
        if ("toggle".equals(action)) {
            Bridge.command(Bridge.TOGGLE, 0);
        } else if ("next".equals(action)) {
            Bridge.command(Bridge.NEXT, 0);
        } else if ("previous".equals(action)) {
            Bridge.command(Bridge.PREVIOUS, 0);
        }
        started = true;
        // Android ends the app unless this says so at once, whatever plays.
        foreground(notification());
        main.removeCallbacks(idle);
        if (now == null) {
            // The app begins without screens, and Rust tells what plays in a moment.
            main.postDelayed(idle, BEGIN);
        } else {
            update();
        }
        return START_NOT_STICKY;
    }

    @Override
    public BrowserRoot onGetRoot(String caller, int uid, Bundle hints) {
        if (!known(caller, uid)) {
            return null;
        }
        Pictures.lend(this, caller);
        return new BrowserRoot("/", null);
    }

    private boolean known(String caller, int uid) {
        if (uid == Process.myUid() || uid == Process.SYSTEM_UID) {
            return true;
        }
        PackageManager packages = getPackageManager();
        String[] owned = packages.getPackagesForUid(uid);
        if (owned == null || !List.of(owned).contains(caller)) {
            return false;
        }
        if (CARS.contains(caller)) {
            return true;
        }
        try {
            ApplicationInfo info = packages.getApplicationInfo(caller, 0);
            return (info.flags & ApplicationInfo.FLAG_SYSTEM) != 0;
        } catch (PackageManager.NameNotFoundException gone) {
            return false;
        }
    }

    @Override
    public void onLoadChildren(String parent, Result<List<MediaBrowser.MediaItem>> result) {
        result.detach();
        new Thread(() -> {
            String[] rows = Bridge.children(parent);
            List<MediaBrowser.MediaItem> all = new ArrayList<>();
            for (int i = 0; rows != null && i + 4 < rows.length; i += 5) {
                MediaDescription.Builder row = new MediaDescription.Builder()
                    .setMediaId(rows[i])
                    .setTitle(rows[i + 1])
                    .setSubtitle(rows[i + 2]);
                if (!rows[i + 3].isEmpty()) {
                    row.setIconUri(Pictures.cover(rows[i + 3]));
                }
                all.add(new MediaBrowser.MediaItem(row.build(), rows[i + 4].isEmpty()
                    ? MediaBrowser.MediaItem.FLAG_PLAYABLE
                    : MediaBrowser.MediaItem.FLAG_BROWSABLE));
            }
            result.sendResult(all);
        }, "car").start();
    }

    private void foreground(Notification notification) {
        try {
            if (Build.VERSION.SDK_INT >= 29) {
                startForeground(ID, notification,
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK);
            } else {
                startForeground(ID, notification);
            }
        } catch (RuntimeException refused) {
            // Android may refuse it from the background: the notification is shown all the same.
            getSystemService(NotificationManager.class).notify(ID, notification);
        }
    }

    private void update() {
        Now n = now;
        if (n == null) {
            end();
            return;
        }
        MediaMetadata.Builder data = new MediaMetadata.Builder()
            .putString(MediaMetadata.METADATA_KEY_TITLE, n.title)
            .putString(MediaMetadata.METADATA_KEY_ARTIST, n.artist)
            .putString(MediaMetadata.METADATA_KEY_ALBUM, n.album)
            .putLong(MediaMetadata.METADATA_KEY_DURATION, n.duration);
        if (n.cover != null) {
            data.putBitmap(MediaMetadata.METADATA_KEY_ALBUM_ART, n.cover);
        }
        session.setMetadata(data.build());
        int state = n.playing ? PlaybackState.STATE_PLAYING : PlaybackState.STATE_PAUSED;
        session.setPlaybackState(new PlaybackState.Builder()
            .setActions(ACTIONS)
            .setState(state, n.position, n.speed, SystemClock.elapsedRealtime())
            .build());
        Notification notification = notification();
        main.removeCallbacks(idle);
        if (n.playing) {
            if (!started) {
                // Only bound by a car, which must not be what keeps the music going.
                try {
                    startForegroundService(new Intent(this, PlaybackService.class));
                } catch (RuntimeException refused) {
                    // It goes on for as long as the car is there.
                }
            }
            takeFocus();
            listen(true);
            awake.acquire(6 * 60 * 60 * 1000L);
            foreground(notification);
        } else {
            listen(false);
            if (awake.isHeld()) {
                awake.release();
            }
            getSystemService(NotificationManager.class).notify(ID, notification);
            main.postDelayed(idle, IDLE);
        }
    }

    /** A button of the notification; it also brings back a service that ended while paused. */
    static PendingIntent tap(Context context, String action) {
        Intent intent = new Intent(context, PlaybackService.class).setAction(action);
        return PendingIntent.getForegroundService(context, action.hashCode(), intent,
            PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
    }

    private Notification.Action action(int icon, String label, String name) {
        return new Notification.Action.Builder(
            Icon.createWithResource(this, icon), label, tap(this, name)).build();
    }

    private Notification notification() {
        Now n = now;
        boolean playing = n != null && n.playing;
        Intent open = new Intent(this, MainActivity.class)
            .setFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP);
        Notification.Builder note = new Notification.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.ic_stat)
            .setContentTitle(n == null ? "sixhz" : n.title)
            .setContentText(n == null ? "" : n.artist)
            .setContentIntent(PendingIntent.getActivity(this, 0, open,
                PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT))
            .setVisibility(Notification.VISIBILITY_PUBLIC)
            .setOngoing(playing)
            .setShowWhen(false)
            .addAction(action(android.R.drawable.ic_media_previous, "Anterior", "previous"))
            .addAction(playing
                ? action(android.R.drawable.ic_media_pause, "Pausar", "toggle")
                : action(android.R.drawable.ic_media_play, "Tocar", "toggle"))
            .addAction(action(android.R.drawable.ic_media_next, "Próxima", "next"))
            .setStyle(new Notification.MediaStyle()
                .setMediaSession(session.getSessionToken())
                .setShowActionsInCompactView(0, 1, 2));
        if (n != null && n.cover != null) {
            note.setLargeIcon(n.cover);
        }
        return note.build();
    }

    /** Refused during a call: the music waits. */
    private void takeFocus() {
        if (!focused) {
            focused = audio.requestAudioFocus(focus) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED;
            if (!focused) {
                Bridge.command(Bridge.PAUSE, 0);
            }
        }
    }

    private void focusChanged(int change) {
        switch (change) {
            case AudioManager.AUDIOFOCUS_LOSS:
                focused = false;
                resume = false;
                Bridge.command(Bridge.PAUSE, 0);
                break;
            case AudioManager.AUDIOFOCUS_LOSS_TRANSIENT:
                resume = now != null && now.playing;
                Bridge.command(Bridge.PAUSE, 0);
                break;
            case AudioManager.AUDIOFOCUS_GAIN:
                if (resume) {
                    resume = false;
                    Bridge.command(Bridge.PLAY, 0);
                }
                break;
            default:
                // A short sound of another app: Android lowers the music by itself.
                break;
        }
    }

    private void listen(boolean on) {
        if (on == listening) {
            return;
        }
        listening = on;
        if (!on) {
            unregisterReceiver(unplugged);
            return;
        }
        IntentFilter filter = new IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY);
        if (Build.VERSION.SDK_INT >= 33) {
            registerReceiver(unplugged, filter, Context.RECEIVER_EXPORTED);
        } else {
            registerReceiver(unplugged, filter);
        }
    }

    /** Paused for long: the notification may go, and the service with it. */
    private void idle() {
        if (now == null) {
            end();
            return;
        }
        if (now.playing) {
            return;
        }
        stopForeground(STOP_FOREGROUND_DETACH);
        started = false;
        stopSelf();
    }

    private void end() {
        stopForeground(STOP_FOREGROUND_REMOVE);
        started = false;
        stopSelf();
    }

    /**
     * Swiped away from the recent apps. What plays goes on, with its controls in the notification,
     * also after a call that interrupted it. Paused, the app closes, after the queue was saved.
     */
    @Override
    public void onTaskRemoved(Intent intent) {
        main.postDelayed(() -> {
            boolean wanted = resume || (now != null && now.playing);
            if (!wanted && Bridge.activity == null) {
                end();
                Process.killProcess(Process.myPid());
            }
        }, 1500);
    }

    @Override
    public void onDestroy() {
        main.removeCallbacks(idle);
        listen(false);
        if (awake.isHeld()) {
            awake.release();
        }
        if (wifi.isHeld()) {
            wifi.release();
        }
        if (focused) {
            audio.abandonAudioFocusRequest(focus);
            focused = false;
        }
        session.setActive(false);
        session.release();
        if (running == this) {
            running = null;
        }
        super.onDestroy();
    }
}
