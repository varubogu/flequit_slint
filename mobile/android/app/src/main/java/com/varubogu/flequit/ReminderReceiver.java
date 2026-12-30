package com.varubogu.flequit;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;

/**
 * Woken by the system when a reminder is due, or when alarms were dropped.
 *
 * <p>Runs without the activity, often in a process started just for this.
 * Android discards alarms on a reboot and when exact alarms are disallowed, so
 * those events register the next one again. Reminders missed while the device
 * was off are shown then.
 */
public final class ReminderReceiver extends BroadcastReceiver {

    static final String ACTION_ALARM = "com.varubogu.flequit.REMINDER_ALARM";

    @Override
    public void onReceive(Context context, Intent intent) {
        // Every action in the manifest calls for the same work, and it only ever
        // shows what is due, so the action needs no check.
        Reminders.deliverDue(context.getApplicationContext());
    }
}
