package app.sixhz;

import android.bluetooth.BluetoothA2dp;
import android.bluetooth.BluetoothAdapter;
import android.bluetooth.BluetoothDevice;
import android.bluetooth.BluetoothManager;
import android.bluetooth.BluetoothProfile;
import android.companion.AssociationInfo;
import android.companion.AssociationRequest;
import android.companion.BluetoothDeviceFilter;
import android.companion.CompanionDeviceManager;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.IntentSender;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import java.lang.reflect.InvocationTargetException;
import java.util.List;

/**
 * Which codec the Bluetooth headphones get the sound in. Android has no open way to ask: the
 * method is there but hidden, and since Android 13 it answers only an app that the listener linked
 * to the headphones. It also tells of changes by itself. Whatever fails here, the music goes on.
 */
final class Codec {
    /** The answers of read() that are not a codec, as codec.rs knows them. */
    private static final String ASK = "ask";
    private static final String LINK = "link";
    private static final String UNTOLD = "untold";

    private static final String CHANGED =
        "android.bluetooth.a2dp.profile.action.CODEC_CONFIG_CHANGED";
    private static final String STATUS = "android.bluetooth.extra.CODEC_STATUS";

    private static final Handler MAIN = new Handler(Looper.getMainLooper());
    private static boolean started;
    private static boolean connecting;
    private static volatile BluetoothA2dp a2dp;
    /** What Android last told by itself, and of which headphones. */
    private static volatile String told = "";
    private static volatile String toldOf = "";
    /** Linking the app to the headphones did not work: it is not offered again. */
    private static volatile boolean refused;

    private Codec() {}

    static void start(Context context) {
        if (started) {
            return;
        }
        started = true;
        BroadcastReceiver receiver = new BroadcastReceiver() {
            @Override
            public void onReceive(Context c, Intent intent) {
                changed(intent);
            }
        };
        IntentFilter filter = new IntentFilter(CHANGED);
        try {
            if (Build.VERSION.SDK_INT >= 33) {
                // The Bluetooth of Android counts as another app. No other may send this one.
                context.registerReceiver(receiver, filter, Context.RECEIVER_EXPORTED);
            } else {
                context.registerReceiver(receiver, filter);
            }
        } catch (RuntimeException no) {
            // Then only read() tells, when it is asked.
        }
    }

    @SuppressWarnings("deprecation")
    private static void changed(Intent intent) {
        try {
            Bundle extras = intent.getExtras();
            Object status = extras == null ? null : extras.get(STATUS);
            Object device = extras == null ? null : extras.get(BluetoothDevice.EXTRA_DEVICE);
            if (status != null && device instanceof BluetoothDevice) {
                toldOf = ((BluetoothDevice) device).getAddress();
                told = status.toString();
            }
        } catch (RuntimeException no) {
            told = "";
        }
    }

    private static BluetoothAdapter adapter(Context context) {
        BluetoothManager manager = context.getSystemService(BluetoothManager.class);
        return manager == null ? null : manager.getAdapter();
    }

    /** The answer comes later, and read() finds it then. */
    private static void connect(Context context) {
        if (connecting) {
            return;
        }
        BluetoothAdapter adapter = adapter(context);
        connecting = adapter != null && adapter.getProfileProxy(
            context, new BluetoothProfile.ServiceListener() {
                @Override
                public void onServiceConnected(int profile, BluetoothProfile proxy) {
                    a2dp = (BluetoothA2dp) proxy;
                }

                @Override
                public void onServiceDisconnected(int profile) {
                    a2dp = null;
                    connecting = false;
                }
            }, BluetoothProfile.A2DP);
    }

    /** The headphones that play, or else the first that are connected. */
    private static BluetoothDevice device(BluetoothA2dp from) {
        List<BluetoothDevice> all = from.getConnectedDevices();
        for (BluetoothDevice device : all) {
            if (from.isA2dpPlaying(device)) {
                return device;
            }
        }
        return all.isEmpty() ? null : all.get(0);
    }

    /**
     * The codec in the words of Android, which codec.rs reads; or one of the answers above; or
     * nothing while it is not known yet.
     */
    static String read(Context context) {
        if (!Bridge.has(Bridge.BLUETOOTH)) {
            return ASK;
        }
        try {
            BluetoothA2dp from = a2dp;
            if (from == null) {
                connect(context);
                return "";
            }
            BluetoothDevice device = device(from);
            if (device == null) {
                return "";
            }
            String status = ask(from, device);
            if (status != null) {
                return status;
            }
            if (!told.isEmpty() && device.getAddress().equals(toldOf)) {
                return told;
            }
            boolean canLink = Build.VERSION.SDK_INT >= 33 && !refused;
            return canLink && !linked(context, device) ? LINK : UNTOLD;
        } catch (RuntimeException no) {
            return UNTOLD;
        }
    }

    private static String ask(BluetoothA2dp from, BluetoothDevice device) {
        try {
            Object status = BluetoothA2dp.class
                .getMethod("getCodecStatus", BluetoothDevice.class).invoke(from, device);
            return status == null ? null : status.toString();
        } catch (InvocationTargetException | NoSuchMethodException | IllegalAccessException no) {
            return null;
        }
    }

    private static boolean linked(Context context, BluetoothDevice device) {
        if (Build.VERSION.SDK_INT < 33) {
            return false;
        }
        CompanionDeviceManager manager = context.getSystemService(CompanionDeviceManager.class);
        if (manager == null) {
            return true;
        }
        for (AssociationInfo one : manager.getMyAssociations()) {
            if (one.getDeviceMacAddress() != null
                && one.getDeviceMacAddress().toString().equalsIgnoreCase(device.getAddress())) {
                return true;
            }
        }
        return false;
    }

    /** Android asks the listener whether the app may be linked to the headphones. */
    static void link() {
        MAIN.post(() -> {
            MainActivity activity = Bridge.activity;
            BluetoothA2dp from = a2dp;
            if (Build.VERSION.SDK_INT < 33 || activity == null || from == null) {
                return;
            }
            try {
                BluetoothDevice device = device(from);
                if (device != null) {
                    link(activity, device);
                }
            } catch (RuntimeException no) {
                refused = true;
            }
        });
    }

    private static void link(MainActivity activity, BluetoothDevice device) {
        if (Build.VERSION.SDK_INT < 33) {
            return;
        }
        AssociationRequest request = new AssociationRequest.Builder()
            .addDeviceFilter(new BluetoothDeviceFilter.Builder()
                .setAddress(device.getAddress()).build())
            .setSingleDevice(true)
            .build();
        activity.getSystemService(CompanionDeviceManager.class).associate(
            request, MAIN::post, new CompanionDeviceManager.Callback() {
                @Override
                public void onAssociationPending(IntentSender question) {
                    try {
                        activity.startIntentSenderForResult(question, 0, null, 0, 0, 0);
                    } catch (IntentSender.SendIntentException no) {
                        refused = true;
                    }
                }

                @Override
                public void onFailure(CharSequence why) {
                    // The listener may say no and try again later: that is no refusal.
                }
            });
    }
}
