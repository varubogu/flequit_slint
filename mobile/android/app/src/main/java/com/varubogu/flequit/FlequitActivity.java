package com.varubogu.flequit;

import android.app.Activity;
import android.content.ComponentCallbacks2;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;
import android.provider.DocumentsContract;
import android.provider.OpenableColumns;
import android.util.Log;
import java.io.IOException;

/**
 * Bridges the Android APIs the Rust platform layer cannot reach on its own.
 *
 * <p>The Storage Access Framework, a login page in the browser and the activity
 * lifecycle all deliver their results to the {@link Activity}, not to whoever
 * asked. This class forwards them to {@code crates/flequit-platform/src/platform/android.rs}, which holds
 * the pending request and the lifecycle observers.
 *
 * <p>Reminders go through here too, because native threads can call methods of
 * this object but cannot look up the app's own classes. {@link Reminders} does
 * the work, also when there is no activity.
 *
 * <p>It deliberately holds no state of its own: Android may recreate the
 * activity at any time, and a pick that was in flight is then simply reported
 * as cancelled.
 */
public final class FlequitActivity extends android.app.NativeActivity {

    private static final String TAG = "flequit";

    /** Matches {@code LifecycleEvent::from_code} on the Rust side. */
    private static final int LIFECYCLE_SUSPEND = 0;
    private static final int LIFECYCLE_RESUME = 1;
    private static final int LIFECYCLE_LOW_MEMORY = 2;

    static {
        // Same name as the cdylib produced by `cargo build -p flequit-app`.
        System.loadLibrary("flequit_app");
    }

    private static native void nativeOnActivityResult(
            int requestCode, int resultCode, String uri, String displayName);

    private static native void nativeOnLoginReturn(String address);

    private static native void nativeOnLifecycleEvent(int event);

    // --- Storage Access Framework -----------------------------------------

    /**
     * Opens the system document picker. Called from Rust via JNI.
     *
     * @param mimeType MIME type to filter on, or {@code *}{@code /}{@code *}
     * @param requestCode echoed back to {@link #onActivityResult}
     */
    public void pickDocument(String mimeType, int requestCode) {
        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        intent.setType(mimeType);
        // Asking for persistable access here is what lets the app re-read the
        // document after a restart; taking the grant happens in onActivityResult.
        intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION
                | Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION);
        startActivityForResult(intent, requestCode);
    }

    /**
     * Opens the system "save as" picker. Called from Rust via JNI.
     *
     * @param suggestedName file name shown to the user
     * @param requestCode echoed back to {@link #onActivityResult}
     */
    public void createDocument(String suggestedName, int requestCode) {
        Intent intent = new Intent(Intent.ACTION_CREATE_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        intent.setType("application/octet-stream");
        intent.putExtra(Intent.EXTRA_TITLE, suggestedName);
        intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION
                | Intent.FLAG_GRANT_WRITE_URI_PERMISSION
                | Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION);
        startActivityForResult(intent, requestCode);
    }

    /**
     * Opens the system folder picker. Called from Rust via JNI.
     *
     * @param requestCode echoed back to {@link #onActivityResult}
     */
    public void pickFolder(int requestCode) {
        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE);
        intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION
                | Intent.FLAG_GRANT_WRITE_URI_PERMISSION
                | Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION
                | Intent.FLAG_GRANT_PREFIX_URI_PERMISSION);
        startActivityForResult(intent, requestCode);
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);

        Uri uri = resultCode == Activity.RESULT_OK && data != null ? data.getData() : null;
        String reference = null;
        String displayName = null;

        if (uri != null) {
            reference = uri.toString();
            // A tree URI cannot be queried; Rust asks for a folder's name itself.
            displayName = DocumentsContract.isTreeUri(uri) ? null : queryDisplayName(uri);
            takePersistablePermission(uri, data.getFlags());
        }

        // Rust resolves the pending request even when the result is a cancel,
        // so this is called unconditionally.
        nativeOnActivityResult(requestCode, resultCode, reference, displayName);
    }

    /** Reads the user-visible file name; SAF URIs do not contain one. */
    private String queryDisplayName(Uri uri) {
        try (Cursor cursor = getContentResolver().query(uri, null, null, null, null)) {
            if (cursor != null && cursor.moveToFirst()) {
                int column = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME);
                if (column >= 0) {
                    return cursor.getString(column);
                }
            }
        } catch (Exception error) {
            // The name is cosmetic: Rust falls back to the URI.
            Log.w(TAG, "could not read the document display name", error);
        }
        return null;
    }

    /**
     * Converts the one-shot grant into one that survives a restart.
     *
     * <p>Without this the URI stops working as soon as the process dies, which
     * would silently break any reference the app persisted.
     */
    private void takePersistablePermission(Uri uri, int intentFlags) {
        int flags = intentFlags
                & (Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_GRANT_WRITE_URI_PERMISSION);
        if (flags == 0) {
            return;
        }
        try {
            getContentResolver().takePersistableUriPermission(uri, flags);
        } catch (SecurityException error) {
            // Some providers refuse; the URI still works for this session.
            Log.w(TAG, "could not persist access to the selected document", error);
        }
    }

    // --- Login page ----------------------------------------------------------

    /**
     * Receives the address a login page led to; the manifest names its scheme.
     *
     * <p>An address that starts a new process is ignored: only the process that
     * opened the page can use the answer.
     */
    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        Uri address = intent.getData();
        if (Intent.ACTION_VIEW.equals(intent.getAction()) && address != null) {
            nativeOnLoginReturn(address.toString());
        }
    }

    // --- Picked folders ------------------------------------------------------

    /** The name of a picked folder, or null. Called from Rust via JNI. */
    public String folderName(String tree) throws IOException {
        return SyncFolders.name(getContentResolver(), tree);
    }

    /** Lists the files below {@code path}. Called from Rust via JNI. */
    public String listFolder(String tree, String path) throws IOException {
        return SyncFolders.list(getContentResolver(), tree, path);
    }

    /** Reads a file, or returns null when there is none. Called from Rust via JNI. */
    public byte[] readFolderFile(String tree, String path) throws IOException {
        return SyncFolders.read(getContentResolver(), tree, path);
    }

    /** Replaces a file. Called from Rust via JNI. */
    public void writeFolderFile(String tree, String path, byte[] contents) throws IOException {
        SyncFolders.write(getContentResolver(), tree, path, contents);
    }

    /** Removes a file if it is there. Called from Rust via JNI. */
    public void removeFolderFile(String tree, String path) throws IOException {
        SyncFolders.remove(getContentResolver(), tree, path);
    }

    // --- Reminders ---------------------------------------------------------

    /** Shows a notification now. Called from Rust via JNI. */
    public void showReminder(String id, String title, String body) {
        Reminders.show(getApplicationContext(), id, title, body);
    }

    /** Schedules a reminder that fires even if the app is gone. Called from Rust via JNI. */
    public void scheduleReminder(String id, String title, String body, long atMillis) {
        Reminders.schedule(getApplicationContext(), id, title, body, atMillis);
    }

    /** Makes the given reminders the only scheduled ones. Called from Rust via JNI. */
    public void replaceReminders(String[] ids, String[] titles, String[] bodies, long[] atMillis) {
        Reminders.replaceAll(getApplicationContext(), ids, titles, bodies, atMillis);
    }

    /** Withdraws a scheduled or showing reminder. Called from Rust via JNI. */
    public void cancelReminder(String id) {
        Reminders.cancel(getApplicationContext(), id);
    }

    // --- Lifecycle ---------------------------------------------------------

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
    }

    @Override
    protected void onPause() {
        super.onPause();
        nativeOnLifecycleEvent(LIFECYCLE_SUSPEND);
    }

    @Override
    protected void onResume() {
        super.onResume();
        nativeOnLifecycleEvent(LIFECYCLE_RESUME);
    }

    @Override
    public void onTrimMemory(int level) {
        super.onTrimMemory(level);
        // Below RUNNING_LOW the system is only hinting; reacting to every hint
        // would drop caches the app is about to need again.
        if (level >= ComponentCallbacks2.TRIM_MEMORY_RUNNING_LOW) {
            nativeOnLifecycleEvent(LIFECYCLE_LOW_MEMORY);
        }
    }
}
