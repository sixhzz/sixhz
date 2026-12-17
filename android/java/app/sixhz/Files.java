package app.sixhz;

import android.app.Activity;
import android.app.PendingIntent;
import android.content.ActivityNotFoundException;
import android.content.ContentResolver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentSender;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.media.MediaScannerConnection;
import android.net.Uri;
import android.os.Build;
import android.provider.MediaStore;
import android.provider.OpenableColumns;
import java.io.ByteArrayOutputStream;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.ArrayList;
import java.util.List;

/**
 * Changes to the music files of the listener: each one is asked for in a dialog of Android, which
 * also has the trash the repeated ones go to. And the picture for a cover, from the gallery.
 */
final class Files {
    /** What was asked for, as bridge.rs numbers them, and the codes of the requests. */
    static final int WRITE = 61;
    static final int TRASH = 62;
    static final int PICTURE = 63;
    static final int FILE = 64;

    private static final String WRITE_PERMISSION = "android.permission.WRITE_EXTERNAL_STORAGE";
    /** The longest side of a cover, and the largest file that is taken as it is. */
    private static final int SIDE = 1400;
    private static final int LARGEST = 3 << 20;
    private static final int LARGEST_FILE = 64 << 20;

    private Files() {}

    /** The music file at `path`, as Android calls it; null when it does not know the file. */
    private static Uri find(ContentResolver files, String path) {
        String[] columns = Build.VERSION.SDK_INT >= 30
            ? new String[] {MediaStore.Audio.Media._ID, MediaStore.Audio.Media.VOLUME_NAME}
            : new String[] {MediaStore.Audio.Media._ID};
        Uri all = MediaStore.Audio.Media.EXTERNAL_CONTENT_URI;
        String where = MediaStore.Audio.Media.DATA + "=?";
        try (Cursor row = files.query(all, columns, where, new String[] {path}, null)) {
            if (row == null || !row.moveToFirst()) {
                return null;
            }
            if (Build.VERSION.SDK_INT >= 30) {
                return MediaStore.Audio.Media.getContentUri(row.getString(1), row.getLong(0));
            }
            return Uri.withAppendedPath(all, Long.toString(row.getLong(0)));
        }
    }

    /** Asks the listener whether the app may change the files, or move them to the trash. */
    static void ask(Activity activity, int what, String[] paths) {
        if (Build.VERSION.SDK_INT < 30) {
            askBefore30(activity, what);
            return;
        }
        ContentResolver files = activity.getContentResolver();
        List<Uri> found = new ArrayList<>();
        for (String path : paths) {
            Uri uri = find(files, path);
            if (uri != null) {
                found.add(uri);
            }
        }
        if (found.isEmpty()) {
            Bridge.granted(what, false);
            return;
        }
        try {
            PendingIntent ask = what == TRASH
                ? MediaStore.createTrashRequest(files, found, true)
                : MediaStore.createWriteRequest(files, found);
            activity.startIntentSenderForResult(ask.getIntentSender(), what, null, 0, 0, 0);
        } catch (IntentSender.SendIntentException | RuntimeException refused) {
            Bridge.granted(what, false);
        }
    }

    /** These have no trash, so that nothing is deleted there; changing files takes a permission. */
    private static void askBefore30(Activity activity, int what) {
        if (what == TRASH) {
            Bridge.granted(what, false);
        } else if (activity.checkSelfPermission(WRITE_PERMISSION)
                == PackageManager.PERMISSION_GRANTED) {
            Bridge.granted(what, true);
        } else {
            activity.requestPermissions(new String[] {WRITE_PERMISSION}, WRITE);
        }
    }

    /** Writes what is in the file `from` over the music file at `path`. True when all of it is. */
    static boolean put(Context context, String path, String from) {
        ContentResolver files = context.getContentResolver();
        try (InputStream in = new FileInputStream(from);
                OutputStream out = open(files, path)) {
            if (out == null) {
                return false;
            }
            byte[] part = new byte[1 << 16];
            int n;
            while ((n = in.read(part)) > 0) {
                out.write(part, 0, n);
            }
            out.flush();
        } catch (IOException | RuntimeException failed) {
            return false;
        }
        MediaScannerConnection.scanFile(context, new String[] {path}, null, null);
        return true;
    }

    private static OutputStream open(ContentResolver files, String path) throws IOException {
        if (Build.VERSION.SDK_INT < 30) {
            return new FileOutputStream(path);
        }
        Uri uri = find(files, path);
        return uri == null ? null : files.openOutputStream(uri, "rwt");
    }

    /** Only the picture that is chosen is seen by the app, so this takes no permission. */
    static void choosePicture(Activity activity) {
        Intent intent = new Intent(Intent.ACTION_GET_CONTENT)
            .addCategory(Intent.CATEGORY_OPENABLE)
            .setType("image/*");
        try {
            activity.startActivityForResult(intent, PICTURE);
        } catch (ActivityNotFoundException none) {
            Bridge.picture(new byte[0]);
        }
    }

    /** Any file, for what is not music nor a picture. Also without a permission. */
    static void chooseFile(Activity activity) {
        Intent intent = new Intent(Intent.ACTION_GET_CONTENT)
            .addCategory(Intent.CATEGORY_OPENABLE)
            .setType("*/*");
        try {
            activity.startActivityForResult(intent, FILE);
        } catch (ActivityNotFoundException none) {
            Bridge.file("", new byte[0]);
        }
    }

    static void fileChosen(Context context, Uri uri) {
        new Thread(() -> {
            String name = "";
            byte[] bytes;
            ContentResolver files = context.getContentResolver();
            String[] columns = {OpenableColumns.DISPLAY_NAME};
            try (Cursor row = files.query(uri, columns, null, null, null);
                    InputStream in = files.openInputStream(uri)) {
                if (row != null && row.moveToFirst() && row.getString(0) != null) {
                    name = row.getString(0);
                }
                bytes = Http.all(in, LARGEST_FILE + 1);
                if (bytes.length > LARGEST_FILE) {
                    bytes = new byte[0];
                }
            } catch (IOException | RuntimeException | OutOfMemoryError unreadable) {
                bytes = new byte[0];
            }
            Bridge.file(name, bytes);
        }, "file").start();
    }

    static void chosen(Context context, Uri uri) {
        new Thread(() -> {
            byte[] bytes;
            try {
                bytes = read(context.getContentResolver(), uri);
            } catch (IOException | RuntimeException | OutOfMemoryError unreadable) {
                bytes = new byte[0];
            }
            Bridge.picture(bytes);
        }, "picture").start();
    }

    private static byte[] read(ContentResolver files, Uri uri) throws IOException {
        BitmapFactory.Options size = new BitmapFactory.Options();
        size.inJustDecodeBounds = true;
        try (InputStream in = files.openInputStream(uri)) {
            BitmapFactory.decodeStream(in, null, size);
        }
        boolean plain = "image/jpeg".equals(size.outMimeType)
            || "image/png".equals(size.outMimeType);
        if (plain && Math.max(size.outWidth, size.outHeight) <= 2 * SIDE) {
            try (InputStream in = files.openInputStream(uri)) {
                byte[] all = Http.all(in, LARGEST + 1);
                if (all.length <= LARGEST) {
                    return all;
                }
            }
        }
        // Too large, or of a kind that players do not know, as the HEIC of the camera.
        BitmapFactory.Options small = new BitmapFactory.Options();
        small.inSampleSize = 1;
        while (Math.max(size.outWidth, size.outHeight) / small.inSampleSize >= 2 * SIDE) {
            small.inSampleSize *= 2;
        }
        Bitmap image;
        try (InputStream in = files.openInputStream(uri)) {
            image = BitmapFactory.decodeStream(in, null, small);
        }
        if (image == null) {
            return new byte[0];
        }
        float scale = (float) SIDE / Math.max(image.getWidth(), image.getHeight());
        if (scale < 1f) {
            int width = Math.max(1, Math.round(image.getWidth() * scale));
            int height = Math.max(1, Math.round(image.getHeight() * scale));
            image = Bitmap.createScaledBitmap(image, width, height, true);
        }
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        image.compress(Bitmap.CompressFormat.JPEG, 92, out);
        return out.toByteArray();
    }
}