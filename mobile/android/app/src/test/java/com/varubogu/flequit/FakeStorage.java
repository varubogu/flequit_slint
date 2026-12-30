package com.varubogu.flequit;

import android.content.ContentProvider;
import android.content.ContentValues;
import android.content.pm.ProviderInfo;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.Bundle;
import android.os.ParcelFileDescriptor;
import android.provider.DocumentsContract;
import android.provider.DocumentsContract.Document;
import java.io.File;
import java.io.FileNotFoundException;
import java.io.IOException;
import java.nio.file.Files;
import java.util.LinkedHashMap;
import java.util.Map;

/** A storage app that keeps documents in memory, except for their contents. */
public final class FakeStorage extends ContentProvider {

    static final String AUTHORITY = "com.example.storage";
    static final String ROOT = "root";

    static final class Item {
        String parent;
        String name;
        String mimeType;
        File file;
        long modified;
    }

    final Map<String, Item> items = new LinkedHashMap<>();
    int flags = Document.FLAG_SUPPORTS_DELETE | Document.FLAG_SUPPORTS_RENAME;
    /** How many more queries answer that they are still loading. */
    int loading;
    /** Appended to the name of every new file, as some providers do. */
    String extension = "";
    private int nextId;

    @Override
    public void attachInfo(android.content.Context context, ProviderInfo info) {
        super.attachInfo(context, info);
        add(null, "Picked", Document.MIME_TYPE_DIR, ROOT);
    }

    @Override
    public boolean onCreate() {
        return true;
    }

    private String add(String parent, String name, String mimeType, String id) {
        Item item = new Item();
        item.parent = parent;
        item.name = name;
        item.mimeType = mimeType;
        item.modified = 1000 + nextId;
        if (!mimeType.equals(Document.MIME_TYPE_DIR)) {
            try {
                item.file = Files.createTempFile("storage", "").toFile();
            } catch (IOException error) {
                throw new IllegalStateException(error);
            }
        }
        items.put(id, item);
        return id;
    }

    String put(String parent, String name, String contents) throws IOException {
        String id = add(parent, name, "application/octet-stream", "id" + nextId++);
        Files.write(items.get(id).file.toPath(), contents.getBytes("UTF-8"));
        return id;
    }

    String directory(String parent, String name) {
        return add(parent, name, Document.MIME_TYPE_DIR, "id" + nextId++);
    }

    /** The contents of the only file with that name. */
    String contents(String name) throws IOException {
        String found = null;
        for (Item item : items.values()) {
            if (item.name.equals(name)) {
                if (found != null) {
                    throw new IllegalStateException("two files named " + name);
                }
                found = new String(Files.readAllBytes(item.file.toPath()), "UTF-8");
            }
        }
        return found;
    }

    @Override
    public Cursor query(Uri uri, String[] columns, String where, String[] args, String order) {
        MatrixCursor cursor = new MatrixCursor(columns);
        String id = DocumentsContract.getDocumentId(uri);
        if (!items.containsKey(id)) {
            throw new IllegalArgumentException("no document " + id);
        }
        if (uri.getLastPathSegment().equals("children")) {
            if (loading > 0) {
                loading--;
                Bundle extras = new Bundle();
                extras.putBoolean(DocumentsContract.EXTRA_LOADING, true);
                cursor.setExtras(extras);
                return cursor;
            }
            for (Map.Entry<String, Item> entry : items.entrySet()) {
                if (id.equals(entry.getValue().parent)) {
                    addRow(cursor, entry.getKey(), entry.getValue());
                }
            }
        } else {
            addRow(cursor, id, items.get(id));
        }
        return cursor;
    }

    private void addRow(MatrixCursor cursor, String id, Item item) {
        cursor.newRow()
                .add(Document.COLUMN_DOCUMENT_ID, id)
                .add(Document.COLUMN_DISPLAY_NAME, item.name)
                .add(Document.COLUMN_MIME_TYPE, item.mimeType)
                .add(Document.COLUMN_SIZE, item.file == null ? null : item.file.length())
                .add(Document.COLUMN_LAST_MODIFIED, item.modified)
                .add(Document.COLUMN_FLAGS, flags);
    }

    @Override
    public Bundle call(String method, String argument, Bundle extras) {
        Uri uri = extras.getParcelable("uri");
        String id = DocumentsContract.getDocumentId(uri);
        Item item = items.get(id);
        if (item == null) {
            throw new IllegalArgumentException("no document " + id);
        }
        String name = extras.getString(Document.COLUMN_DISPLAY_NAME);
        Bundle result = new Bundle();
        switch (method) {
            case "android:createDocument":
                String mimeType = extras.getString(Document.COLUMN_MIME_TYPE);
                boolean isDirectory = Document.MIME_TYPE_DIR.equals(mimeType);
                String created = add(
                        id, free(id, name + (isDirectory ? "" : extension)), mimeType,
                        "id" + nextId++);
                result.putParcelable(
                        "uri", DocumentsContract.buildDocumentUriUsingTree(uri, created));
                return result;
            case "android:renameDocument":
                // Real providers may give a renamed document another id.
                items.remove(id);
                item.name = free(item.parent, name);
                String renamed = "id" + nextId++;
                items.put(renamed, item);
                result.putParcelable(
                        "uri", DocumentsContract.buildDocumentUriUsingTree(uri, renamed));
                return result;
            case "android:deleteDocument":
                items.remove(id);
                return result;
            default:
                throw new UnsupportedOperationException(method);
        }
    }

    private String free(String parent, String name) {
        for (Item item : items.values()) {
            if (parent.equals(item.parent) && name.equals(item.name)) {
                return name + " (1)";
            }
        }
        return name;
    }

    @Override
    public ParcelFileDescriptor openFile(Uri uri, String mode) throws FileNotFoundException {
        Item item = items.get(DocumentsContract.getDocumentId(uri));
        if (item == null) {
            throw new FileNotFoundException(uri.toString());
        }
        return ParcelFileDescriptor.open(item.file, ParcelFileDescriptor.parseMode(mode));
    }

    @Override
    public String getType(Uri uri) {
        return null;
    }

    @Override
    public Uri insert(Uri uri, ContentValues values) {
        throw new UnsupportedOperationException();
    }

    @Override
    public int delete(Uri uri, String where, String[] args) {
        throw new UnsupportedOperationException();
    }

    @Override
    public int update(Uri uri, ContentValues values, String where, String[] args) {
        throw new UnsupportedOperationException();
    }
}
