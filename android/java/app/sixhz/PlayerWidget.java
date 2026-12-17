package app.sixhz;

import android.app.PendingIntent;
import android.appwidget.AppWidgetManager;
import android.appwidget.AppWidgetProvider;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.widget.RemoteViews;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;

/**
 * The player on the home screen: what plays and its buttons, which go to PlaybackService. What it
 * shows is kept on disk, since Android may draw it while the app is closed.
 */
public class PlayerWidget extends AppWidgetProvider {
    private static final String KEPT = "widget";
    /** Widgets may not carry large pictures. */
    private static final int SIDE = 200;

    private static Bitmap shown;

    /** `title` is null when nothing is in the queue, and `cover` when the music has none. */
    static void show(Context context, String title, String artist, Bitmap cover,
                     boolean playing) {
        SharedPreferences kept = context.getSharedPreferences(KEPT, Context.MODE_PRIVATE);
        if (cover != shown || cover == null) {
            shown = cover;
            keep(context, cover);
        }
        // Not playing after the app was closed, whatever it did last.
        kept.edit().putString("title", title).putString("artist", artist).apply();
        AppWidgetManager widgets = AppWidgetManager.getInstance(context);
        ComponentName me = new ComponentName(context, PlayerWidget.class);
        if (widgets != null && widgets.getAppWidgetIds(me).length > 0) {
            widgets.updateAppWidget(me, draw(context, title, artist, playing));
        }
    }

    private static File picture(Context context) {
        return new File(context.getFilesDir(), "widget.png");
    }

    private static void keep(Context context, Bitmap cover) {
        File file = picture(context);
        if (cover == null) {
            file.delete();
            return;
        }
        int most = Math.max(cover.getWidth(), cover.getHeight());
        Bitmap small = most <= SIDE ? cover : Bitmap.createScaledBitmap(cover,
            Math.max(1, cover.getWidth() * SIDE / most),
            Math.max(1, cover.getHeight() * SIDE / most), true);
        try (FileOutputStream out = new FileOutputStream(file)) {
            small.compress(Bitmap.CompressFormat.PNG, 100, out);
        } catch (IOException full) {
            file.delete();
        }
    }

    private static RemoteViews draw(Context context, String title, String artist,
                                    boolean playing) {
        RemoteViews views = new RemoteViews(context.getPackageName(), R.layout.widget);
        views.setTextViewText(R.id.title, title == null ? "sixhz" : title);
        views.setTextViewText(R.id.artist, artist == null ? "Nada na fila" : artist);
        Bitmap cover = BitmapFactory.decodeFile(picture(context).getPath());
        if (cover == null) {
            views.setImageViewResource(R.id.cover, R.mipmap.ic_launcher);
        } else {
            views.setImageViewBitmap(R.id.cover, cover);
        }
        views.setImageViewResource(R.id.toggle, playing ? R.drawable.ic_pause : R.drawable.ic_play);
        Intent open = new Intent(context, MainActivity.class)
            .setFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_SINGLE_TOP);
        views.setOnClickPendingIntent(R.id.widget, PendingIntent.getActivity(context, 1, open,
            PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT));
        views.setOnClickPendingIntent(R.id.previous, PlaybackService.tap(context, "previous"));
        views.setOnClickPendingIntent(R.id.toggle, PlaybackService.tap(context, "toggle"));
        views.setOnClickPendingIntent(R.id.next, PlaybackService.tap(context, "next"));
        return views;
    }

    @Override
    public void onUpdate(Context context, AppWidgetManager widgets, int[] ids) {
        SharedPreferences kept = context.getSharedPreferences(KEPT, Context.MODE_PRIVATE);
        widgets.updateAppWidget(ids, draw(context, kept.getString("title", null),
            kept.getString("artist", null), PlaybackService.isPlaying()));
    }
}