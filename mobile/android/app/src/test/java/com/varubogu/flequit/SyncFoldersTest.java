package com.varubogu.flequit;

import static org.junit.Assert.assertArrayEquals;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertThrows;

import android.content.ContentResolver;
import android.provider.DocumentsContract;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;

@RunWith(RobolectricTestRunner.class)
@Config(manifest = Config.NONE, sdk = 34)
public final class SyncFoldersTest {

    private static final String TREE =
            DocumentsContract.buildTreeDocumentUri(FakeStorage.AUTHORITY, FakeStorage.ROOT)
                    .toString();
    private static final String PATH = "flequit/devices/a/project.automerge";

    private FakeStorage storage;
    private ContentResolver resolver;

    @Before
    public void setUp() {
        storage = Robolectric.setupContentProvider(FakeStorage.class, FakeStorage.AUTHORITY);
        resolver = RuntimeEnvironment.getApplication().getContentResolver();
    }

    private static byte[] bytes(String text) {
        return text.getBytes(StandardCharsets.UTF_8);
    }

    private void write(String path, String contents) throws IOException {
        SyncFolders.write(resolver, TREE, path, bytes(contents));
    }

    @Test
    public void writtenFilesAreListedAndReadBack() throws IOException {
        assertEquals("", SyncFolders.list(resolver, TREE, "flequit"));
        write(PATH, "first");
        write("flequit/requests/a.json", "{}");

        String listing = SyncFolders.list(resolver, TREE, "flequit");
        assertEquals(2, listing.split("\n").length);
        assertEquals("5", listing.split("\t")[0]);
        assertEquals(PATH, listing.split("\n")[0].split("\t")[2]);
        assertArrayEquals(bytes("first"), SyncFolders.read(resolver, TREE, PATH));
        assertNull(SyncFolders.read(resolver, TREE, "flequit/devices/a/other"));
        assertEquals("Picked", SyncFolders.name(resolver, TREE));
    }

    @Test
    public void writingAgainReplacesTheFile() throws IOException {
        write(PATH, "a long first version");
        write(PATH, "second");
        assertEquals("second", storage.contents("project.automerge"));
        assertNull(storage.contents("project.automerge.tmp"));
        assertNull(storage.contents("project.automerge (1)"));
    }

    @Test
    public void whatAnInterruptedWriteLeftIsCleanedUp() throws IOException {
        write(PATH, "first");
        String parent = null;
        for (FakeStorage.Item item : storage.items.values()) {
            if (item.name.equals("project.automerge")) {
                parent = item.parent;
            }
        }
        storage.put(parent, "project.automerge.tmp", "half");
        write(PATH, "second");
        assertEquals("second", storage.contents("project.automerge"));
        assertNull(storage.contents("project.automerge.tmp"));
    }

    @Test
    public void storageThatCannotRenameIsWrittenInPlace() throws IOException {
        storage.flags = android.provider.DocumentsContract.Document.FLAG_SUPPORTS_DELETE;
        write(PATH, "a long first version");
        write(PATH, "second");
        assertEquals("second", storage.contents("project.automerge"));
        assertNull(storage.contents("project.automerge.tmp"));
    }

    @Test
    public void storageThatCanOnlyWriteStillGetsTheFile() throws IOException {
        storage.flags = 0;
        write(PATH, "a long first version");
        write(PATH, "second");
        assertEquals("second", storage.contents("project.automerge"));
    }

    @Test
    public void aFileAnotherDeviceReplacedIsFoundAgain() throws IOException {
        String flequit = storage.directory(FakeStorage.ROOT, "flequit");
        String old = storage.put(flequit, "x", "old");
        SyncFolders.list(resolver, TREE, "flequit");
        storage.items.remove(old);
        storage.put(flequit, "x", "new");
        assertArrayEquals(bytes("new"), SyncFolders.read(resolver, TREE, "flequit/x"));
    }

    @Test
    public void aDirectoryRemovedElsewhereIsMadeAgain() throws IOException {
        write(PATH, "first");
        storage.items.keySet().removeIf(id -> !id.equals(FakeStorage.ROOT));
        write(PATH, "second");
        assertArrayEquals(bytes("second"), SyncFolders.read(resolver, TREE, PATH));
    }

    @Test
    public void theNewestOfTwoFilesWithOneNameCounts() throws IOException {
        String flequit = storage.directory(FakeStorage.ROOT, "flequit");
        storage.put(flequit, "x", "old");
        storage.put(flequit, "x", "newer");
        assertEquals(1, SyncFolders.list(resolver, TREE, "flequit").split("\n").length);
        assertArrayEquals(bytes("newer"), SyncFolders.read(resolver, TREE, "flequit/x"));
    }

    @Test
    public void aFolderStillLoadingIsWaitedForAndNotTakenAsEmpty() throws IOException {
        write(PATH, "first");
        storage.loading = 2;
        assertEquals(1, SyncFolders.list(resolver, TREE, "flequit").split("\n").length);
        storage.loading = Integer.MAX_VALUE;
        assertThrows(IOException.class, () -> SyncFolders.list(resolver, TREE, "flequit"));
    }

    @Test
    public void storageThatChangesFileNamesIsRefused() {
        storage.extension = ".bin";
        storage.flags = DocumentsContract.Document.FLAG_SUPPORTS_DELETE;
        assertThrows(IOException.class, () -> write(PATH, "first"));
    }

    @Test
    public void removingTwiceIsFine() throws IOException {
        write(PATH, "first");
        SyncFolders.remove(resolver, TREE, PATH);
        SyncFolders.remove(resolver, TREE, PATH);
        assertNull(SyncFolders.read(resolver, TREE, PATH));
    }
}
