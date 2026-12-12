package app.sixhz;

import android.app.Activity;
import android.content.ActivityNotFoundException;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.ContentResolver;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.provider.OpenableColumns;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;

/**
 * Brings the text of an equalizer profile to Rust: from a file the listener chooses in the document
 * picker of Android, which needs no permission, or from the clipboard.
 */
final class Profiles {
    static final int REQUEST = 60;
    /** A profile is a few lines: anything this long is something else. */
    private static final int LONGEST = 1 << 20;

    private Profiles() {}

    static void choose(Activity activity) {
        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT)
            .addCategory(Intent.CATEGORY_OPENABLE)
            .setType("*/*")
            // Some file apps do not know that a .txt is text.
            .putExtra(Intent.EXTRA_MIME_TYPES,
                new String[] {"text/*", "application/octet-stream"});
        try {
            activity.startActivityForResult(intent, REQUEST);
        } catch (ActivityNotFoundException none) {
            Bridge.profile("", null);
        }
    }

    /** The listener chose `uri`. A file may come from the network, so it is read apart. */
    static void chosen(Activity activity, Uri uri) {
        ContentResolver files = activity.getContentResolver();
        new Thread(() -> {
            String name = "";
            String text = null;
            try {
                name = name(files, uri);
                text = read(files, uri);
            } catch (IOException | RuntimeException unreadable) {
                // Rust tells the listener.
            }
            Bridge.profile(name, text);
        }, "profile").start();
    }

    private static String name(ContentResolver files, Uri uri) {
        String[] column = {OpenableColumns.DISPLAY_NAME};
        try (Cursor row = files.query(uri, column, null, null, null)) {
            if (row != null && row.moveToFirst() && !row.isNull(0)) {
                return row.getString(0);
            }
        }
        return "";
    }

    private static String read(ContentResolver files, Uri uri) throws IOException {
        try (InputStream in = files.openInputStream(uri)) {
            if (in == null) {
                return null;
            }
            ByteArrayOutputStream all = new ByteArrayOutputStream();
            byte[] part = new byte[8192];
            int n;
            while (all.size() < LONGEST && (n = in.read(part)) > 0) {
                all.write(part, 0, n);
            }
            return new String(all.toByteArray(), StandardCharsets.UTF_8);
        }
    }

    /** Android tells the listener when an app reads the clipboard: only on their tap. */
    static void paste(Activity activity) {
        ClipData clip = activity.getSystemService(ClipboardManager.class).getPrimaryClip();
        String text = null;
        if (clip != null && clip.getItemCount() > 0) {
            CharSequence copied = clip.getItemAt(0).coerceToText(activity);
            text = copied == null ? null : copied.toString();
        }
        Bridge.profile("", text == null ? "" : text);
    }
}