package app.sixhz;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.media.AudioDeviceCallback;
import android.media.AudioDeviceInfo;
import android.media.AudioManager;
import android.os.Build;
import android.os.Handler;

/** Where Android can send the sound: lists it for Rust, and says when something comes or goes. */
final class Outputs {
    private static AudioDeviceCallback watching;
    /** Told by Android each time a volume moves, also by the keys. */
    private static BroadcastReceiver moved;
    /** The most the music volume of Android may be now, from 1 to 100. */
    private static volatile int most = 100;

    private Outputs() {}

    /** Once for the life of the process. Android answers at once with what is already there. */
    static void watch(Context context, Handler main) {
        if (watching != null) {
            return;
        }
        watching = new AudioDeviceCallback() {
            @Override
            public void onAudioDevicesAdded(AudioDeviceInfo[] added) {
                Bridge.outputsChanged();
            }

            @Override
            public void onAudioDevicesRemoved(AudioDeviceInfo[] removed) {
                Bridge.outputsChanged();
            }
        };
        context.getSystemService(AudioManager.class).registerAudioDeviceCallback(watching, main);
    }

    /** A line for each output, as outs.rs reads it: number, type, rates and name, with tabs. */
    static String list(Context context) {
        StringBuilder all = new StringBuilder();
        AudioManager audio = context.getSystemService(AudioManager.class);
        for (AudioDeviceInfo out : audio.getDevices(AudioManager.GET_DEVICES_OUTPUTS)) {
            all.append(out.getId()).append('\t').append(out.getType()).append('\t');
            String between = "";
            for (int rate : out.getSampleRates()) {
                all.append(between).append(rate);
                between = ",";
            }
            CharSequence name = out.getProductName();
            String plain = name == null ? "" : name.toString().replaceAll("\\s+", " ");
            all.append('\t').append(plain).append('\n');
        }
        return all.toString();
    }

    /**
     * The listener limited the volume of the output that plays. From now on the music volume of
     * Android is brought down to this whenever it goes above it, and never up.
     */
    static void limit(Context context, Handler main, int percent) {
        most = percent;
        if (percent < 100 && moved == null) {
            moved = new BroadcastReceiver() {
                @Override
                public void onReceive(Context c, Intent intent) {
                    hold(c);
                }
            };
            IntentFilter filter = new IntentFilter("android.media.VOLUME_CHANGED_ACTION");
            if (Build.VERSION.SDK_INT >= 33) {
                context.registerReceiver(
                    moved, filter, null, main, Context.RECEIVER_NOT_EXPORTED);
            } else {
                context.registerReceiver(moved, filter, null, main);
            }
        }
        hold(context);
    }

    private static void hold(Context context) {
        int percent = most;
        if (percent >= 100) {
            return;
        }
        AudioManager audio = context.getSystemService(AudioManager.class);
        int top = audio.getStreamMaxVolume(AudioManager.STREAM_MUSIC);
        int allowed = Math.max(1, top * percent / 100);
        if (audio.getStreamVolume(AudioManager.STREAM_MUSIC) > allowed) {
            try {
                audio.setStreamVolume(AudioManager.STREAM_MUSIC, allowed, 0);
            } catch (SecurityException refused) {
                // "Do not disturb" may hold the volume where it is.
            }
        }
    }

    /** Where the music volume is, from 0 to 1. */
    static float volume(Context context) {
        AudioManager audio = context.getSystemService(AudioManager.class);
        int top = Math.max(1, audio.getStreamMaxVolume(AudioManager.STREAM_MUSIC));
        return (float) audio.getStreamVolume(AudioManager.STREAM_MUSIC) / top;
    }

    /** The rate the mixer of Android works at, or 0 when it does not say. */
    static int mixerRate(Context context) {
        String rate = context.getSystemService(AudioManager.class)
            .getProperty(AudioManager.PROPERTY_OUTPUT_SAMPLE_RATE);
        try {
            return rate == null ? 0 : Integer.parseInt(rate);
        } catch (NumberFormatException strange) {
            return 0;
        }
    }
}