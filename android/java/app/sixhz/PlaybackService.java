package app.sixhz;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.ServiceInfo;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.drawable.Icon;
import android.media.AudioAttributes;
import android.media.AudioFocusRequest;
import android.media.AudioManager;
import android.media.MediaMetadata;
import android.media.VolumeProvider;
import android.media.session.MediaSession;
import android.media.session.PlaybackState;
import android.os.Build;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.PowerManager;
import android.os.Process;
import android.os.SystemClock;

/**
 * Keeps the music going with the screen off: a foreground service with a media session, whose
 * notification and lock screen controls send their taps to the player in Rust. It holds the audio
 * focus, so a call or another player pauses the music, and pauses when headphones are unplugged.
 */
public class PlaybackService extends Service {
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
        boolean playing;
        Bitmap cover;
    }

    private static Now now;
    private static PlaybackService running;
    /** The volume of the app, from 0 to 100, while it is the one that counts; otherwise -1. */
    private static int remote = -1;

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
                     long duration, long position, boolean playing, byte[] cover) {
        Now next = new Now();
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

    static void hide() {
        now = null;
        if (running != null) {
            running.end();
        }
    }

    @Override
    public void onCreate() {
        super.onCreate();
        running = this;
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
        });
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
        // Android ends the app unless this says so at once, whatever plays.
        foreground(notification());
        update();
        return START_NOT_STICKY;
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
        long actions = PlaybackState.ACTION_PLAY | PlaybackState.ACTION_PAUSE
            | PlaybackState.ACTION_PLAY_PAUSE | PlaybackState.ACTION_SKIP_TO_NEXT
            | PlaybackState.ACTION_SKIP_TO_PREVIOUS | PlaybackState.ACTION_SEEK_TO
            | PlaybackState.ACTION_STOP;
        int state = n.playing ? PlaybackState.STATE_PLAYING : PlaybackState.STATE_PAUSED;
        session.setPlaybackState(new PlaybackState.Builder()
            .setActions(actions)
            .setState(state, n.position, n.playing ? 1f : 0f, SystemClock.elapsedRealtime())
            .build());
        Notification notification = notification();
        main.removeCallbacks(idle);
        if (n.playing) {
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
    private PendingIntent tap(String action) {
        Intent intent = new Intent(this, PlaybackService.class).setAction(action);
        return PendingIntent.getForegroundService(this, action.hashCode(), intent,
            PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
    }

    private Notification.Action action(int icon, String label, String name) {
        return new Notification.Action.Builder(
            Icon.createWithResource(this, icon), label, tap(name)).build();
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
        if (now != null && now.playing) {
            return;
        }
        stopForeground(STOP_FOREGROUND_DETACH);
        stopSelf();
    }

    private void end() {
        stopForeground(STOP_FOREGROUND_REMOVE);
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

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}
