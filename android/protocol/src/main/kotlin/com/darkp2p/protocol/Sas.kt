package com.darkp2p.protocol

import java.security.MessageDigest

/**
 * The safety number: six digits both people compare out of band, so a link
 * altered in transit (two rooms joined by someone in the middle) shows.
 *
 * Commit and reveal, as in ZRTP. Each side's `hello` offers [Capabilities.SAS]
 * and carries `sasCommit` = SHA-256("darkp2p/v3/sas-commit" ‖ sasNonce) of a
 * fresh 32-byte nonce. Its `hello-ack` reveals that nonce as `sasNonce`, but
 * only after the peer's own commitment arrived, and each nonce is revealed at
 * most once. A side that sees a revealed nonce that does not match the
 * commitment fails the session. Neither side can pick its nonce after seeing
 * the other's, so someone in the middle cannot grind for matching numbers.
 *
 * The number is HKDF-SHA256 with the room key as input, salt = initNonce ‖
 * respNonce ‖ initSasNonce ‖ respSasNonce and info = "darkp2p/v3/sas:" + the
 * lowercase room ID; the first 4 bytes, big endian, modulo 10^6, shown as
 * "123 456". The room ID is in it so that a link altered only in its room ID
 * still gives different numbers.
 *
 * It does not help against someone who has the original link and also runs
 * the signaling server: they can join both rooms with the real key and pass
 * every frame through, and both sides then see the same number.
 */
public object Sas {
    public const val NONCE_LEN: Int = 32
    public const val COMMIT_LEN: Int = 32

    private val COMMIT_PREFIX = "darkp2p/v3/sas-commit".toByteArray(Charsets.US_ASCII)
    private const val INFO_PREFIX = "darkp2p/v3/sas:"
    private val ROOM_ID = Regex("^[a-fA-F0-9]{16,64}$")

    public fun commit(sasNonce: ByteArray): ByteArray {
        require(sasNonce.size == NONCE_LEN) { "SAS nonce must be 32 bytes" }
        val digest = MessageDigest.getInstance("SHA-256")
        digest.update(COMMIT_PREFIX)
        digest.update(sasNonce)
        return digest.digest()
    }

    /** True when [sasNonce] is the nonce behind [commitment]. */
    public fun opens(commitment: ByteArray, sasNonce: ByteArray): Boolean =
        sasNonce.size == NONCE_LEN && commitment.size == COMMIT_LEN && MessageDigest.isEqual(commit(sasNonce), commitment)

    public fun number(roomKey: RoomKey, roomId: String, nonces: SessionNonces, initSasNonce: ByteArray, respSasNonce: ByteArray): String {
        require(ROOM_ID.matches(roomId)) { "Invalid room ID" }
        require(initSasNonce.size == NONCE_LEN && respSasNonce.size == NONCE_LEN) { "SAS nonce must be 32 bytes" }
        val salt = nonces.init + nonces.resp + initSasNonce + respSasNonce
        val info = (INFO_PREFIX + roomId.lowercase()).toByteArray(Charsets.US_ASCII)
        val bits = roomKey.deriveBytes(salt, info, 4)
        val value = ((bits[0].toLong() and 0xFF) shl 24) or ((bits[1].toLong() and 0xFF) shl 16) or
            ((bits[2].toLong() and 0xFF) shl 8) or (bits[3].toLong() and 0xFF)
        val digits = (value % 1_000_000).toString().padStart(6, '0')
        return digits.substring(0, 3) + " " + digits.substring(3)
    }
}

/** What the room screen shows for the safety number of a verified session. */
public sealed interface SafetyNumber {
    /** Six digits as "123 456". */
    public data class Shown(val digits: String) : SafetyNumber

    /** The peer's app or page does not offer the safety number. */
    public data object PeerTooOld : SafetyNumber

    /** The session was renewed without a fresh hello on one side; reconnecting both sides gives one. */
    public data object Renewed : SafetyNumber
}
