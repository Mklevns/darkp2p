package com.darkp2p.service

import java.io.File
import kotlin.test.Test
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class SendableUrisTest {
    private val pkg = "com.darkp2p.app"

    @Test
    fun `only another app's content URIs may be opened for sending`() {
        // What the system picker and other apps' shares hand over.
        assertTrue(SendableUris.allowed("content", "com.android.externalstorage.documents", pkg, "com.android.externalstorage"))
        assertTrue(SendableUris.allowed("content", "media", pkg, "com.android.providers.media.module"))
        assertTrue(SendableUris.allowed("CONTENT", "com.example.files", pkg, null))
        // A share from an app whose own name starts like ours is still another app.
        assertTrue(SendableUris.allowed("content", "com.darkp2p.application.files", pkg, "com.darkp2p.application"))

        // file:// opens with this app's rights: its private files would go to the room.
        assertFalse(SendableUris.allowed("file", null, pkg, null))
        assertFalse(SendableUris.allowed("file", "", pkg, null))
        assertFalse(SendableUris.allowed("android.resource", pkg, pkg, null))
        assertFalse(SendableUris.allowed(null, "com.example.files", pkg, null))
        assertFalse(SendableUris.allowed("content", null, pkg, null))
        assertFalse(SendableUris.allowed("content", "", pkg, null))

        // This app's own providers, by owner or by name.
        assertFalse(SendableUris.allowed("content", "com.example.files", pkg, pkg))
        assertFalse(SendableUris.allowed("content", pkg, pkg, null))
        assertFalse(SendableUris.allowed("content", "$pkg.fileprovider", pkg, null))
        assertFalse(SendableUris.allowed("content", "COM.DARKP2P.APP.androidx-startup", pkg, null))
    }

    @Test
    fun `a descriptor into the app's own storage is recognised under any spelling`() {
        val roots = listOf(File("/data/user/0/$pkg"), File("/data/data/$pkg"), File("/storage/emulated/0/Android/data/$pkg/"))
        assertTrue(SendableUris.insidePrivate("/data/user/0/$pkg/files/vault.bin", roots))
        assertTrue(SendableUris.insidePrivate("/data/data/$pkg/shared_prefs/settings.xml", roots))
        assertTrue(SendableUris.insidePrivate("/data/data/$pkg", roots))
        assertTrue(SendableUris.insidePrivate("/data/data/$pkg/cache/../files/vault.bin", roots))
        assertTrue(SendableUris.insidePrivate("/storage/emulated/0/Android/data/$pkg/files/x", roots))

        assertFalse(SendableUris.insidePrivate("/data/data/$pkg.other/files/x", roots))
        assertFalse(SendableUris.insidePrivate("/storage/emulated/0/Download/report.pdf", roots))
        assertFalse(SendableUris.insidePrivate("pipe:[12345]", roots))
        assertFalse(SendableUris.insidePrivate("/data/data/other/files/x", emptyList()))
    }
}
