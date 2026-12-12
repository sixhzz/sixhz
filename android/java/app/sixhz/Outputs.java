package app.sixhz;

import android.content.Context;
import android.media.AudioDeviceCallback;
import android.media.AudioDeviceInfo;
import android.media.AudioManager;
import android.os.Handler;

/** Where Android can send the sound: lists it for Rust, and says when something comes or goes. */
final class Outputs {
    private static AudioDeviceCallback watching;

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