package com.varubogu.flequit;

import android.app.AlarmManager;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.os.Build;
import android.util.Log;
import java.util.HashSet;
import java.util.Map;
import java.util.Set;
import org.json.JSONException;
import org.json.JSONObject;

/**
 * Scheduled reminders that outlive the app's process.
 *
 * <p>{@link AlarmManager} starts the process again for {@link ReminderReceiver},
 * without the activity and without the Rust library. Everything a reminder shows
 * is therefore kept here, in the app's private preferences.
 *
 * <p>Only one alarm is registered at a time, for the earliest reminder: Android
 * caps the number of alarms per app, and drops them all on a reboot anyway, so
 * the stored list has to be the source of truth.
 */
final class Reminders {

    private static final String TAG = "flequit";
    private static final String STORE = "reminders";

    /** Android remembers the user's choices per channel, so the id must stay stable. */
    private static final String CHANNEL_ID = "flequit.reminders";
    private static final String CHANNEL_NAME = "Reminders";

    private static final String KEY_TITLE = "title";
    private static final String KEY_BODY = "body";
    private static final String KEY_AT = "at";

    private Reminders() {}

    /** Adds a reminder, or replaces the one with the same id. */
    static synchronized void schedule(
            Context context, String id, String title, String body, long atMillis) {
        SharedPreferences store = store(context);
        store.edit().putString(id, encode(title, body, atMillis)).commit();
        armNext(context, store);
    }

    /** Withdraws a reminder, and its notification if it is already showing. */
    static synchronized void cancel(Context context, String id) {
        SharedPreferences store = store(context);
        store.edit().remove(id).commit();
        armNext(context, store);
        context.getSystemService(NotificationManager.class).cancel(id, 0);
    }

    /**
     * Makes the given reminders the only scheduled ones.
     *
     * <p>A stored reminder that is already due is shown first: the caller lists
     * only future ones, so it would otherwise be lost when the app is opened
     * just before a late alarm.
     */
    static synchronized void replaceAll(
            Context context, String[] ids, String[] titles, String[] bodies, long[] atMillis) {
        SharedPreferences store = store(context);
        Set<String> delivered = showDue(context, store);
        SharedPreferences.Editor editor = store.edit().clear();
        for (int i = 0; i < ids.length; i++) {
            if (!delivered.contains(ids[i])) {
                editor.putString(ids[i], encode(titles[i], bodies[i], atMillis[i]));
            }
        }
        editor.commit();
        armNext(context, store);
    }

    /** Shows every reminder whose time has come and registers the next alarm. */
    static synchronized void deliverDue(Context context) {
        SharedPreferences store = store(context);
        Set<String> delivered = showDue(context, store);
        // Removed only after showing: if the process dies in between, the
        // reminder is shown again under the same tag instead of being lost.
        SharedPreferences.Editor editor = store.edit();
        for (String id : delivered) {
            editor.remove(id);
        }
        editor.commit();
        armNext(context, store);
    }

    /** Shows a notification now. The id replaces an earlier one instead of stacking. */
    static void show(Context context, String id, String title, String body) {
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        // Creating a channel that already exists does nothing.
        manager.createNotificationChannel(new NotificationChannel(
                CHANNEL_ID, CHANNEL_NAME, NotificationManager.IMPORTANCE_DEFAULT));

        // The same intent as the launcher's, so a running app comes to the front.
        Intent open = new Intent(context, FlequitActivity.class)
                .setAction(Intent.ACTION_MAIN)
                .addCategory(Intent.CATEGORY_LAUNCHER)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        Notification notification = new Notification.Builder(context, CHANNEL_ID)
                .setContentTitle(title)
                .setContentText(body)
                .setContentIntent(PendingIntent.getActivity(
                        context, 0, open, PendingIntent.FLAG_IMMUTABLE))
                .setAutoCancel(true)
                // A framework drawable until the app ships icons of its own.
                .setSmallIcon(android.R.drawable.ic_dialog_info)
                .build();
        manager.notify(id, 0, notification);
    }

    private static Set<String> showDue(Context context, SharedPreferences store) {
        long now = System.currentTimeMillis();
        Set<String> delivered = new HashSet<>();
        for (Map.Entry<String, ?> entry : store.getAll().entrySet()) {
            String id = entry.getKey();
            JSONObject reminder = decode(entry.getValue());
            if (reminder.optLong(KEY_AT) > now) {
                continue;
            }
            delivered.add(id);
            if (!reminder.has(KEY_AT)) {
                continue;
            }
            try {
                show(context, id, reminder.optString(KEY_TITLE), reminder.optString(KEY_BODY));
            } catch (RuntimeException error) {
                // One bad reminder must not keep the others from showing.
                Log.w(TAG, "could not show a reminder", error);
            }
        }
        return delivered;
    }

    /** Points the single alarm at the earliest stored reminder. */
    private static void armNext(Context context, SharedPreferences store) {
        long next = Long.MAX_VALUE;
        for (Object value : store.getAll().values()) {
            next = Math.min(next, decode(value).optLong(KEY_AT));
        }

        AlarmManager alarms = context.getSystemService(AlarmManager.class);
        PendingIntent alarm = PendingIntent.getBroadcast(
                context,
                0,
                new Intent(context, ReminderReceiver.class).setAction(ReminderReceiver.ACTION_ALARM),
                PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
        if (next == Long.MAX_VALUE) {
            alarms.cancel(alarm);
            return;
        }

        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S || alarms.canScheduleExactAlarms()) {
            try {
                alarms.setExactAndAllowWhileIdle(AlarmManager.RTC_WAKEUP, next, alarm);
                return;
            } catch (SecurityException error) {
                Log.w(TAG, "exact alarms were just disallowed", error);
            }
        }
        // Still delivered with the app gone, but up to about an hour late.
        alarms.setAndAllowWhileIdle(AlarmManager.RTC_WAKEUP, next, alarm);
    }

    private static SharedPreferences store(Context context) {
        return context.getSharedPreferences(STORE, Context.MODE_PRIVATE);
    }

    private static String encode(String title, String body, long atMillis) {
        try {
            return new JSONObject()
                    .put(KEY_TITLE, title)
                    .put(KEY_BODY, body)
                    .put(KEY_AT, atMillis)
                    .toString();
        } catch (JSONException error) {
            // Only thrown for a null key or a non-finite number.
            throw new IllegalStateException(error);
        }
    }

    /** An unreadable entry comes back empty, which makes it due and so removed. */
    private static JSONObject decode(Object value) {
        try {
            return new JSONObject(String.valueOf(value));
        } catch (JSONException error) {
            Log.w(TAG, "dropping an unreadable reminder", error);
            return new JSONObject();
        }
    }
}
