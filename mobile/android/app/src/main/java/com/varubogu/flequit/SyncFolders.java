package com.varubogu.flequit;

import android.content.ContentResolver;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;
import android.os.SystemClock;
import android.provider.DocumentsContract;
import android.provider.DocumentsContract.Document;
import java.io.ByteArrayOutputStream;
import java.io.FileNotFoundException;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.LinkedHashMap;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;

/**
 * Files in a folder the user picked with {@code ACTION_OPEN_DOCUMENT_TREE}.
 *
 * <p>Such a folder has no path. Another app answers for it and knows its files
 * by ids, so every step down is a query. Ids found on the way are remembered,
 * and looked up again when one no longer works.
 *
 * <p>Paths are relative to the picked folder and separated by {@code /}. Every
 * method blocks. A folder that is out of reach throws.
 */
final class SyncFolders {

    private static final String BINARY = "application/octet-stream";
    private static final String TEMPORARY = ".tmp";
    private static final int CHUNK = 64 * 1024;
    /** How long a provider may take to fetch a directory before the call fails. */
    private static final int LOADING_TRIES = 25;
    private static final long LOADING_WAIT_MILLIS = 400;

    private static final String[] COLUMNS = {
        Document.COLUMN_DOCUMENT_ID,
        Document.COLUMN_DISPLAY_NAME,
        Document.COLUMN_MIME_TYPE,
        Document.COLUMN_SIZE,
        Document.COLUMN_LAST_MODIFIED,
        Document.COLUMN_FLAGS,
    };

    /** Document ids by {@link #key}. */
    private static final Map<String, String> KNOWN_IDS = new ConcurrentHashMap<>();

    private SyncFolders() {}

    private static final class Entry {
        String id;
        String name;
        boolean isDirectory;
        long size;
        long modified;
        int flags;

        boolean can(int flag) {
            return (flags & flag) != 0;
        }
    }

    /** What the provider calls the picked folder, or null. */
    static String name(ContentResolver resolver, String tree) throws IOException {
        Uri uri = Uri.parse(tree);
        Entry root = describe(resolver, uri, DocumentsContract.getTreeDocumentId(uri));
        return root == null ? null : root.name;
    }

    /**
     * One {@code size \t modified \t path} line for every file below {@code path};
     * -1 stands for a number the provider does not tell.
     */
    static String list(ContentResolver resolver, String tree, String path) throws IOException {
        // Another device may have replaced anything since the last time.
        forget(tree);
        Uri uri = Uri.parse(tree);
        // The picked folder itself has to answer, or everything in it would look deleted.
        String id = DocumentsContract.getTreeDocumentId(uri);
        Map<String, Entry> children = children(resolver, uri, id);
        for (String part : path.split("/")) {
            Entry next = children.get(part);
            if (next == null || !next.isDirectory) {
                return "";
            }
            children = children(resolver, uri, next.id);
        }
        StringBuilder listing = new StringBuilder();
        append(resolver, uri, tree, path, children, listing);
        return listing.toString();
    }

    private static void append(
            ContentResolver resolver,
            Uri uri,
            String tree,
            String path,
            Map<String, Entry> children,
            StringBuilder listing)
            throws IOException {
        for (Entry entry : children.values()) {
            if (entry.name.indexOf('\n') >= 0) {
                continue;
            }
            String childPath = path + "/" + entry.name;
            KNOWN_IDS.put(key(tree, childPath), entry.id);
            if (entry.isDirectory) {
                append(resolver, uri, tree, childPath, children(resolver, uri, entry.id), listing);
            } else {
                listing.append(entry.size)
                        .append('\t')
                        .append(entry.modified)
                        .append('\t')
                        .append(childPath)
                        .append('\n');
            }
        }
    }

    /** The contents, or null when there is no such file. */
    static byte[] read(ContentResolver resolver, String tree, String path) throws IOException {
        Uri uri = Uri.parse(tree);
        String known = KNOWN_IDS.get(key(tree, path));
        if (known != null) {
            try {
                return readDocument(resolver, uri, known);
            } catch (IOException | IllegalArgumentException replaced) {
                forget(tree);
            }
        }
        String id = find(resolver, uri, tree, path);
        return id == null ? null : readDocument(resolver, uri, id);
    }

    private static byte[] readDocument(ContentResolver resolver, Uri tree, String id)
            throws IOException {
        Uri document = DocumentsContract.buildDocumentUriUsingTree(tree, id);
        try (InputStream input = resolver.openInputStream(document)) {
            if (input == null) {
                throw new FileNotFoundException(document.toString());
            }
            ByteArrayOutputStream contents = new ByteArrayOutputStream();
            byte[] chunk = new byte[CHUNK];
            int length;
            while ((length = input.read(chunk)) >= 0) {
                contents.write(chunk, 0, length);
            }
            return contents.toByteArray();
        }
    }

    /**
     * Replaces the file, creating the directories above it.
     *
     * <p>The contents go to a temporary document first, which then takes the
     * place of the old one, so another device never reads a half written file.
     * Providers that cannot rename or delete get it written in place.
     */
    static void write(ContentResolver resolver, String tree, String path, byte[] contents)
            throws IOException {
        Uri uri = Uri.parse(tree);
        int slash = path.lastIndexOf('/');
        String parentPath = slash < 0 ? "" : path.substring(0, slash);
        String name = path.substring(slash + 1);
        Map<String, Entry> siblings;
        String parent = makeDirectories(resolver, uri, tree, parentPath);
        try {
            siblings = children(resolver, uri, parent);
        } catch (IOException | IllegalArgumentException replaced) {
            forget(tree);
            parent = makeDirectories(resolver, uri, tree, parentPath);
            siblings = children(resolver, uri, parent);
        }

        Entry existing = siblings.get(name);
        Entry leftover = siblings.get(name + TEMPORARY);
        if (leftover != null && leftover.can(Document.FLAG_SUPPORTS_DELETE)) {
            delete(resolver, uri, leftover.id);
        }
        if (existing != null && !existing.can(Document.FLAG_SUPPORTS_DELETE)) {
            writeDocument(resolver, uri, existing.id, contents, "wt");
            return;
        }
        String temporary = create(resolver, uri, parent, BINARY, name + TEMPORARY);
        Entry created = describe(resolver, uri, temporary);
        if (created == null || !created.can(Document.FLAG_SUPPORTS_RENAME)) {
            if (created != null && created.can(Document.FLAG_SUPPORTS_DELETE)) {
                delete(resolver, uri, temporary);
            }
            String target =
                    existing != null ? existing.id : create(resolver, uri, parent, BINARY, name);
            writeDocument(resolver, uri, target, contents, "wt");
            requireName(resolver, uri, target, name);
            KNOWN_IDS.put(key(tree, path), target);
            return;
        }
        writeDocument(resolver, uri, temporary, contents, "w");
        if (existing != null) {
            // Renaming onto a taken name would give "name (1)".
            delete(resolver, uri, existing.id);
        }
        Uri renamed =
                DocumentsContract.renameDocument(
                        resolver, DocumentsContract.buildDocumentUriUsingTree(uri, temporary), name);
        String id = renamed == null ? temporary : DocumentsContract.getDocumentId(renamed);
        requireName(resolver, uri, id, name);
        KNOWN_IDS.put(key(tree, path), id);
    }

    private static void writeDocument(
            ContentResolver resolver, Uri tree, String id, byte[] contents, String mode)
            throws IOException {
        Uri document = DocumentsContract.buildDocumentUriUsingTree(tree, id);
        try (OutputStream output = resolver.openOutputStream(document, mode)) {
            if (output == null) {
                throw new FileNotFoundException(document.toString());
            }
            output.write(contents);
        }
    }

    /** Providers may change a name. Other devices would not find the file then. */
    private static void requireName(ContentResolver resolver, Uri tree, String id, String name)
            throws IOException {
        Entry written = describe(resolver, tree, id);
        if (written == null || !name.equals(written.name)) {
            delete(resolver, tree, id);
            throw new IOException("the storage did not keep the file name " + name);
        }
    }

    /** Removes the file. Removing a missing one does nothing. */
    static void remove(ContentResolver resolver, String tree, String path) throws IOException {
        forget(tree);
        Uri uri = Uri.parse(tree);
        String id = find(resolver, uri, tree, path);
        if (id != null) {
            delete(resolver, uri, id);
            KNOWN_IDS.remove(key(tree, path));
        }
    }

    // --- Steps -------------------------------------------------------------

    private static String key(String tree, String path) {
        return tree + "\n" + path;
    }

    private static void forget(String tree) {
        KNOWN_IDS.keySet().removeIf(key -> key.startsWith(tree + "\n"));
    }

    /** The document at {@code path}, or null. */
    private static String find(ContentResolver resolver, Uri uri, String tree, String path)
            throws IOException {
        String id = DocumentsContract.getTreeDocumentId(uri);
        for (String part : path.split("/")) {
            Entry next = children(resolver, uri, id).get(part);
            if (next == null) {
                return null;
            }
            id = next.id;
        }
        KNOWN_IDS.put(key(tree, path), id);
        return id;
    }

    private static String makeDirectories(
            ContentResolver resolver, Uri uri, String tree, String path) throws IOException {
        String id = DocumentsContract.getTreeDocumentId(uri);
        if (path.isEmpty()) {
            return id;
        }
        String known = KNOWN_IDS.get(key(tree, path));
        if (known != null) {
            return known;
        }
        StringBuilder reached = new StringBuilder();
        for (String part : path.split("/")) {
            Entry next = children(resolver, uri, id).get(part);
            if (next == null) {
                id = create(resolver, uri, id, Document.MIME_TYPE_DIR, part);
                requireName(resolver, uri, id, part);
            } else {
                id = next.id;
            }
            reached.append(reached.length() == 0 ? "" : "/").append(part);
            KNOWN_IDS.put(key(tree, reached.toString()), id);
        }
        return id;
    }

    private static String create(
            ContentResolver resolver, Uri tree, String parent, String mimeType, String name)
            throws IOException {
        Uri created =
                DocumentsContract.createDocument(
                        resolver,
                        DocumentsContract.buildDocumentUriUsingTree(tree, parent),
                        mimeType,
                        name);
        if (created == null) {
            throw new IOException("the storage did not create " + name);
        }
        return DocumentsContract.getDocumentId(created);
    }

    private static void delete(ContentResolver resolver, Uri tree, String id) throws IOException {
        if (!DocumentsContract.deleteDocument(
                resolver, DocumentsContract.buildDocumentUriUsingTree(tree, id))) {
            throw new IOException("the storage did not delete a file");
        }
    }

    private static Entry describe(ContentResolver resolver, Uri tree, String id)
            throws IOException {
        Uri document = DocumentsContract.buildDocumentUriUsingTree(tree, id);
        try (Cursor cursor = resolver.query(document, COLUMNS, null, null, null)) {
            return cursor != null && cursor.moveToFirst() ? entry(cursor) : null;
        }
    }

    /**
     * What a directory holds, by name. Of several files with one name, which some
     * cloud storages allow, the newest.
     */
    private static Map<String, Entry> children(ContentResolver resolver, Uri tree, String id)
            throws IOException {
        Uri children = DocumentsContract.buildChildDocumentsUriUsingTree(tree, id);
        for (int tried = 0; tried < LOADING_TRIES; tried++) {
            try (Cursor cursor = resolver.query(children, COLUMNS, null, null, null)) {
                if (cursor == null) {
                    throw new IOException("the storage does not answer");
                }
                // While it still fetches the directory, a provider answers with
                // what it has. What is missing must not pass for deleted.
                Bundle extras = cursor.getExtras();
                if (extras == null || !extras.getBoolean(DocumentsContract.EXTRA_LOADING)) {
                    if (extras != null && extras.getString(DocumentsContract.EXTRA_ERROR) != null) {
                        throw new IOException(extras.getString(DocumentsContract.EXTRA_ERROR));
                    }
                    Map<String, Entry> found = new LinkedHashMap<>();
                    while (cursor.moveToNext()) {
                        Entry entry = entry(cursor);
                        Entry other = found.get(entry.name);
                        if (other == null || other.modified < entry.modified) {
                            found.put(entry.name, entry);
                        }
                    }
                    return found;
                }
            }
            SystemClock.sleep(LOADING_WAIT_MILLIS);
        }
        throw new IOException("the storage took too long to list a folder");
    }

    /** Reads the row the cursor is on. Providers may leave columns out. */
    private static Entry entry(Cursor cursor) {
        Entry entry = new Entry();
        entry.id = cursor.getString(cursor.getColumnIndexOrThrow(Document.COLUMN_DOCUMENT_ID));
        int name = cursor.getColumnIndex(Document.COLUMN_DISPLAY_NAME);
        entry.name = name < 0 || cursor.isNull(name) ? "" : cursor.getString(name);
        int type = cursor.getColumnIndex(Document.COLUMN_MIME_TYPE);
        entry.isDirectory =
                type >= 0 && Document.MIME_TYPE_DIR.equals(cursor.getString(type));
        entry.size = number(cursor, Document.COLUMN_SIZE, -1);
        entry.modified = number(cursor, Document.COLUMN_LAST_MODIFIED, -1);
        entry.flags = (int) number(cursor, Document.COLUMN_FLAGS, 0);
        return entry;
    }

    private static long number(Cursor cursor, String column, long unknown) {
        int index = cursor.getColumnIndex(column);
        return index < 0 || cursor.isNull(index) ? unknown : cursor.getLong(index);
    }
}
