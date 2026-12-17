package app.sixhz;

import android.content.Context;
import android.content.SharedPreferences;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Base64;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.security.GeneralSecurityException;
import java.security.Key;
import java.security.KeyStore;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.spec.GCMParameterSpec;

/**
 * Passwords and sessions, closed with a key that stays in the key store of Android: the file they
 * are in says nothing to who copies it.
 */
final class Vault {
    private static final String STORE = "AndroidKeyStore";
    private static final String ALIAS = "sixhz";
    private static final String WAY = "AES/GCM/NoPadding";

    private Vault() {}

    private static SharedPreferences kept(Context context) {
        return context.getSharedPreferences("vault", Context.MODE_PRIVATE);
    }

    private static Key key() throws GeneralSecurityException, IOException {
        KeyStore store = KeyStore.getInstance(STORE);
        store.load(null);
        Key key = store.getKey(ALIAS, null);
        if (key != null) {
            return key;
        }
        KeyGenerator maker = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, STORE);
        int both = KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT;
        maker.init(new KeyGenParameterSpec.Builder(ALIAS, both)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .build());
        return maker.generateKey();
    }

    static synchronized boolean save(Context context, String name, String text) {
        try {
            Cipher cipher = Cipher.getInstance(WAY);
            cipher.init(Cipher.ENCRYPT_MODE, key());
            byte[] iv = cipher.getIV();
            byte[] closed = cipher.doFinal(text.getBytes(StandardCharsets.UTF_8));
            String both = Base64.encodeToString(iv, Base64.NO_WRAP) + " "
                + Base64.encodeToString(closed, Base64.NO_WRAP);
            return kept(context).edit().putString(name, both).commit();
        } catch (GeneralSecurityException | IOException | RuntimeException refused) {
            return false;
        }
    }

    /** Null when there is none, or when the key is gone. */
    static synchronized String load(Context context, String name) {
        String both = kept(context).getString(name, null);
        if (both == null) {
            return null;
        }
        try {
            String[] parts = both.split(" ", 2);
            Cipher cipher = Cipher.getInstance(WAY);
            byte[] iv = Base64.decode(parts[0], Base64.NO_WRAP);
            cipher.init(Cipher.DECRYPT_MODE, key(), new GCMParameterSpec(128, iv));
            byte[] open = cipher.doFinal(Base64.decode(parts[1], Base64.NO_WRAP));
            return new String(open, StandardCharsets.UTF_8);
        } catch (GeneralSecurityException | IOException | RuntimeException refused) {
            return null;
        }
    }

    static synchronized boolean clear(Context context, String name) {
        return kept(context).edit().remove(name).commit();
    }
}