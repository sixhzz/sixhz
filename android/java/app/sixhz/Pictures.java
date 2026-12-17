package app.sixhz;

import android.content.ContentProvider;
import android.content.ContentValues;
import android.content.Context;
import android.content.Intent;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.provider.OpenableColumns;
import java.io.File;
import java.io.FileNotFoundException;
import java.io.FileOutputStream;
import java.io.IOException;
import java.util.List;

/**
 * Pictures for other apps, which must have been lent each: the covers, to a car, and the card
 * that the listener shares. Nothing can be written.
 */
public class Pictures extends ContentProvider {
    private static final Uri ALL = Uri.parse("content://app.sixhz.pictures");
    private static final String COVER = "cover";
    private static final String CARD = "card";

    /** The cover of the track `id` of the library. */
    static Uri cover(String id) {
        return ALL.buildUpon().appendPath(COVER).appendPath(id).build();
    }

    /** Lets `to` read every cover. */
    static void lend(Context context, String to) {
        Uri covers = ALL.buildUpon().appendPath(COVER).build();
        context.grantUriPermission(to, covers, Intent.FLAG_GRANT_READ_URI_PERMISSION
            | Intent.FLAG_GRANT_PREFIX_URI_PERMISSION);
    }

    /** The file that Rust draws the card into. */
    private static File cardFile(Context context) {
        return new File(context.getCacheDir(), "card.png");
    }

    /** The card, with a number so that no app shows the one before. */
    static Uri card(int number) {
        return ALL.buildUpon().appendPath(CARD).appendPath("sixhz-" + number + ".png").build();
    }

    static File freshCard(Context context) {
        File file = cardFile(context);
        file.delete();
        return file;
    }

    @Override
    public boolean onCreate() {
        return true;
    }

    private static String kind(Uri uri) {
        List<String> path = uri.getPathSegments();
        return path.size() == 2 ? path.get(0) : "";
    }

    @Override
    public ParcelFileDescriptor openFile(Uri uri, String mode) throws FileNotFoundException {
        if (!"r".equals(mode)) {
            throw new FileNotFoundException("read only");
        }
        if (CARD.equals(kind(uri))) {
            return ParcelFileDescriptor.open(
                cardFile(getContext()), ParcelFileDescriptor.MODE_READ_ONLY);
        }
        if (!COVER.equals(kind(uri))) {
            throw new FileNotFoundException();
        }
        Bridge.startBehind(getContext());
        byte[] cover = Bridge.coverOf(uri.getLastPathSegment());
        if (cover == null || cover.length == 0) {
            throw new FileNotFoundException();
        }
        return openPipeHelper(uri, "image/jpeg", null, cover, (to, from, type, options, bytes) -> {
            try (FileOutputStream out = new FileOutputStream(to.getFileDescriptor())) {
                out.write(bytes);
            } catch (IOException closed) {
                // Whoever asked no longer wants it.
            }
        });
    }

    @Override
    public String getType(Uri uri) {
        return CARD.equals(kind(uri)) ? "image/png" : "image/jpeg";
    }

    @Override
    public Cursor query(Uri uri, String[] columns, String where, String[] values, String order) {
        MatrixCursor rows = new MatrixCursor(
            new String[] {OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE});
        if (CARD.equals(kind(uri))) {
            rows.addRow(new Object[] {"sixhz.png", cardFile(getContext()).length()});
        }
        return rows;
    }

    @Override
    public Uri insert(Uri uri, ContentValues values) {
        return null;
    }

    @Override
    public int delete(Uri uri, String where, String[] values) {
        return 0;
    }

    @Override
    public int update(Uri uri, ContentValues values, String where, String[] with) {
        return 0;
    }
}