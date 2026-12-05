package com.darkp2p.service

import java.io.File

/**
 * Which URIs this app may open to send. Another app can hand this one any URI
 * in a share, and `ContentResolver.openFileDescriptor` opens `file://` paths,
 * and this app's own providers, with this app's rights: a share of
 * `file:///data/data/<this app>/...` would otherwise send the app's private
 * files to the room. Only `content://` URIs served by some other app are taken.
 */
public object SendableUris {
    /**
     * Whether a URI with this [scheme] and [authority] may be opened.
     *
     * @param ownPackage this app's package name.
     * @param authorityOwner the package that serves [authority], when the system
     *   knows one (`PackageManager.resolveContentProvider`).
     */
    public fun allowed(scheme: String?, authority: String?, ownPackage: String, authorityOwner: String?): Boolean {
        if (scheme == null || !scheme.equals("content", ignoreCase = true)) return false
        if (authority.isNullOrEmpty()) return false
        if (authorityOwner == ownPackage) return false
        // Providers that are part of this app are named after it, by convention and by
        // every library it carries (FileProvider, androidx.startup): refused even if the
        // system did not say whose they are.
        val name = authority.lowercase()
        val own = ownPackage.lowercase()
        return name != own && !name.startsWith("$own.")
    }

    /**
     * Whether [path], the file an opened descriptor really points to, lies
     * inside one of [privateRoots] (this app's own storage). A second line,
     * for a provider that hands back a descriptor to one of this app's files.
     */
    public fun insidePrivate(path: String, privateRoots: List<File>): Boolean {
        val target = File(path).normalize().path
        return privateRoots.any { root ->
            val base = root.normalize().path.trimEnd(File.separatorChar)
            base.isNotEmpty() && (target == base || target.startsWith(base + File.separatorChar))
        }
    }
}
