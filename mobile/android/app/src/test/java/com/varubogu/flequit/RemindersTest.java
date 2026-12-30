package com.varubogu.flequit;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.robolectric.Shadows.shadowOf;

import android.app.AlarmManager;
import android.app.Notification;
import android.app.NotificationManager;
import android.content.Context;
import android.content.Intent;
import android.os.SystemClock;
import java.time.Duration;
import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;
import org.robolectric.shadows.ShadowAlarmManager;
import org.robolectric.shadows.ShadowAlarmManager.ScheduledAlarm;
import org.robolectric.shadows.ShadowSystemClock;

@RunWith(RobolectricTestRunner.class)
// Instrumented so that System.currentTimeMillis() in our code follows the simulated clock.
@Config(manifest = Config.NONE, sdk = 34, instrumentedPackages = "com.varubogu.flequit")
public final class RemindersTest {

    private static final long MINUTE = 60_000;
    private static final long NOW = 1_800_000_000_000L;

    private Context context;
    private AlarmManager alarms;
    private NotificationManager notifications;

    @Before
    public void setUp() {
        context = RuntimeEnvironment.getApplication();
        alarms = context.getSystemService(AlarmManager.class);
        notifications = context.getSystemService(NotificationManager.class);
        ShadowAlarmManager.setCanScheduleExactAlarms(true);
        SystemClock.setCurrentTimeMillis(NOW);
    }

    private void schedule(String id, long atMillis) {
        Reminders.schedule(context, id, "Flequit", "body of " + id, atMillis);
    }

    /** What the system does when an alarm goes off, or after a reboot. */
    private void wake(String action) {
        new ReminderReceiver().onReceive(context, new Intent(action));
    }

    private Notification shown(String id) {
        return shadowOf(notifications).getNotification(id, 0);
    }

    private ScheduledAlarm onlyAlarm() {
        assertEquals(1, shadowOf(alarms).getScheduledAlarms().size());
        return shadowOf(alarms).getScheduledAlarms().get(0);
    }

    private void assertNoAlarm() {
        assertEquals(0, shadowOf(alarms).getScheduledAlarms().size());
    }

    @Test
    public void oneAlarmWaitsForTheEarliestReminder() {
        schedule("late", NOW + 10 * MINUTE);
        schedule("early", NOW + 5 * MINUTE);

        assertEquals(NOW + 5 * MINUTE, onlyAlarm().getTriggerAtMs());
        assertEquals(AlarmManager.RTC_WAKEUP, onlyAlarm().getType());
    }

    @Test
    public void aDueReminderIsShownOnceAndTheNextOneArmed() {
        schedule("early", NOW + 5 * MINUTE);
        schedule("late", NOW + 10 * MINUTE);

        ShadowSystemClock.advanceBy(Duration.ofMinutes(6));
        wake(ReminderReceiver.ACTION_ALARM);

        Notification early = shown("early");
        assertNotNull(early);
        assertEquals("body of early", early.extras.getString(Notification.EXTRA_TEXT));
        assertNotNull(early.contentIntent);
        assertNull(shown("late"));
        assertEquals(NOW + 10 * MINUTE, onlyAlarm().getTriggerAtMs());

        notifications.cancelAll();
        wake(ReminderReceiver.ACTION_ALARM);
        assertNull(shown("early"));
    }

    @Test
    public void aRebootRestoresTheAlarmAndShowsWhatWasMissed() {
        schedule("missed", NOW + 5 * MINUTE);
        schedule("later", NOW + 60 * MINUTE);
        alarms.cancel(shadowOf(alarms).getScheduledAlarms().get(0).operation);
        assertNoAlarm();

        ShadowSystemClock.advanceBy(Duration.ofMinutes(30));
        wake(Intent.ACTION_BOOT_COMPLETED);

        assertNotNull(shown("missed"));
        assertNull(shown("later"));
        assertEquals(NOW + 60 * MINUTE, onlyAlarm().getTriggerAtMs());
    }

    @Test
    public void cancellingTheLastReminderRemovesTheAlarm() {
        schedule("only", NOW + 5 * MINUTE);
        Reminders.cancel(context, "only");

        assertNoAlarm();
        ShadowSystemClock.advanceBy(Duration.ofMinutes(6));
        wake(ReminderReceiver.ACTION_ALARM);
        assertNull(shown("only"));
    }

    @Test
    public void replacingWithdrawsWhatIsNotListed() {
        schedule("deleted", NOW + 5 * MINUTE);
        Reminders.replaceAll(
                context,
                new String[] {"kept"},
                new String[] {"Flequit"},
                new String[] {"kept"},
                new long[] {NOW + 10 * MINUTE});

        assertEquals(NOW + 10 * MINUTE, onlyAlarm().getTriggerAtMs());
        ShadowSystemClock.advanceBy(Duration.ofMinutes(11));
        wake(ReminderReceiver.ACTION_ALARM);
        assertNull(shown("deleted"));
        assertNotNull(shown("kept"));
        assertNoAlarm();
    }

    @Test
    public void replacingShowsAReminderWhoseAlarmIsLate() {
        schedule("due", NOW + 5 * MINUTE);
        ShadowSystemClock.advanceBy(Duration.ofMinutes(6));
        Reminders.replaceAll(
                context, new String[0], new String[0], new String[0], new long[0]);

        assertNotNull(shown("due"));
        assertNoAlarm();
    }

    @Test
    public void remindersAreStillArmedWhenExactAlarmsAreDisallowed() {
        ShadowAlarmManager.setCanScheduleExactAlarms(false);
        schedule("inexact", NOW + 5 * MINUTE);

        assertEquals(NOW + 5 * MINUTE, onlyAlarm().getTriggerAtMs());
    }

    @Test
    public void anUnreadableEntryDoesNotStopTheOthers() {
        context.getSharedPreferences("reminders", Context.MODE_PRIVATE)
                .edit().putString("broken", "not json").commit();
        schedule("fine", NOW - MINUTE);
        wake(ReminderReceiver.ACTION_ALARM);

        assertNotNull(shown("fine"));
        assertNull(shown("broken"));
        assertNoAlarm();
    }
}
