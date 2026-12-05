package com.darkp2p.app

import com.darkp2p.protocol.FatalReason
import com.darkp2p.protocol.IceMode
import com.darkp2p.protocol.IpExposure
import com.darkp2p.protocol.LocalPolicy
import com.darkp2p.protocol.Notice
import com.darkp2p.protocol.RoomEvent
import com.darkp2p.protocol.RoomLink
import com.darkp2p.protocol.RoomState
import com.darkp2p.protocol.SafetyNumber
import com.darkp2p.protocol.Transport
import com.google.zxing.RGBLuminanceSource
import java.security.SecureRandom
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

class AppLogicTest {
    // The release server, whatever a debug build was pointed at.
    private val home = "https://darkp2p.com"
    private val link = RoomLink.generate(home, SecureRandom())
    private val onion = "http://${"a".repeat(56)}.onion"

    private fun rooms(text: String?) = LinkIntake.parse(text, home).filterIsInstance<Intake.Room>()

    private fun payments(text: String?) = LinkIntake.parse(text, home).filterIsInstance<Intake.PaymentReturn>()

    @Test
    fun `a default-server link is joined, any other server is asked about first`() {
        val own = rooms(link.shareUrl).single()
        assertTrue(own.trusted)
        assertEquals(link.shareUrl, own.link.shareUrl)
        // The bare "room:key" part (a QR code may carry just that) means the default server.
        assertEquals(link.shareUrl, rooms(link.fragment).single().link.shareUrl)
        assertEquals(link.shareUrl, rooms("  #${link.fragment}\n").single().link.shareUrl)

        for (other in listOf("https://evil.example", "https://darkp2p.com.evil.example", "https://darkp2p.com:8443", onion)) {
            val room = rooms("$other/#${link.fragment}").single()
            assertFalse(room.trusted, other)
            assertEquals(other, room.link.origin)
        }
    }

    @Test
    fun `what is not a room link does nothing`() {
        for (bad in listOf(
            null, "", "   ", "hello", "https://darkp2p.com/", "https://darkp2p.com/#abc", "http://darkp2p.com/#${link.fragment}",
            "javascript:alert(1)#${link.fragment}", "content://x/#${link.fragment}", "file:///sdcard/#${link.fragment}",
            "https://user:pw@darkp2p.com/#${link.fragment}", "x".repeat(3000),
        )) {
            assertEquals(emptyList(), rooms(bad), bad?.take(40))
        }
    }

    @Test
    fun `a payment return is honoured only from the default server and only with a real payment ID`() {
        assertEquals("4000000001", payments("https://darkp2p.com/?NP_id=4000000001").single().paymentId)
        // Together with a room link: both are acted on.
        val both = LinkIntake.parse("https://darkp2p.com/?NP_id=4000000001#${link.fragment}", home)
        assertEquals(1, both.count { it is Intake.Room })
        assertEquals(1, both.count { it is Intake.PaymentReturn })
        assertEquals("7", payments("https://darkp2p.com/?x=1&NP_id=7&y=2").single().paymentId)

        for (bad in listOf(
            "https://evil.example/?NP_id=4000000001", "$onion/?NP_id=4000000001", "https://darkp2p.com/?NP_id=", "https://darkp2p.com/?NP_id=abc",
            "https://darkp2p.com/?NP_id=0", "https://darkp2p.com/?NP_id=1%26orderId=x", "https://darkp2p.com/#${link.fragment}?NP_id=5", "NP_id=5",
        )) {
            assertEquals(emptyList(), payments(bad), bad)
        }
    }

    private val everyState: List<RoomState> = listOf(
        RoomState.Connecting(0, false), RoomState.Connecting(3, true), RoomState.WaitingForPeer, RoomState.Negotiating(IceMode.ALL),
        RoomState.Negotiating(IceMode.RELAY), RoomState.Verifying(Transport.DIRECT, false), RoomState.Verifying(Transport.WS_RELAY, true),
        RoomState.Ready(Transport.DIRECT, IpExposure.EXPOSED, null, null, false, false, true),
        RoomState.Ready(Transport.TURN, IpExposure.MASKED, null, null, false, false, false),
        RoomState.Ready(Transport.WS_RELAY, IpExposure.MASKED, 50, 40, false, true, false),
        RoomState.Interrupted(Transport.DIRECT, false), RoomState.Interrupted(Transport.DIRECT, true), RoomState.RelayBusy, RoomState.RelayIdle,
        RoomState.RelayExhausted(50, true, true), RoomState.RelayExhausted(50, false, false), RoomState.KeyMismatch, RoomState.PeerOutdated,
        RoomState.SafetyCheckFailed, RoomState.RoomFull, RoomState.Fatal(FatalReason.ORIGIN_REJECTED), RoomState.Fatal(FatalReason.INVALID_ROOM),
    )

    @Test
    fun `every room state has words, and the dangerous ones are marked`() {
        val texts = everyState.map(RoomTexts::state)
        assertTrue(texts.all { it != 0 })
        // States a user must be able to tell apart have different words.
        assertNotEquals(RoomTexts.state(RoomState.KeyMismatch), RoomTexts.state(RoomState.PeerOutdated))
        assertNotEquals(RoomTexts.state(RoomState.RelayBusy), RoomTexts.state(RoomState.Verifying(Transport.WS_RELAY, false)))
        assertNotEquals(RoomTexts.state(RoomState.Interrupted(Transport.DIRECT, true)), RoomTexts.state(RoomState.Interrupted(Transport.DIRECT, false)))
        assertEquals(3, listOf(Transport.DIRECT, Transport.TURN, Transport.WS_RELAY).map { RoomTexts.state(RoomState.Ready(it, IpExposure.MASKED, null, null, false, false, false)) }.toSet().size)

        assertTrue(RoomTexts.isProblem(RoomState.KeyMismatch))
        assertTrue(RoomTexts.isProblem(RoomState.SafetyCheckFailed))
        assertNotEquals(RoomTexts.state(RoomState.KeyMismatch), RoomTexts.state(RoomState.SafetyCheckFailed))
        assertTrue(RoomTexts.isProblem(RoomState.RelayExhausted(1, false, false)))
        assertTrue(RoomTexts.isProblem(RoomState.Interrupted(Transport.DIRECT, true)))
        assertFalse(RoomTexts.isProblem(RoomState.WaitingForPeer))
        assertFalse(RoomTexts.isProblem(RoomState.Ready(Transport.DIRECT, IpExposure.EXPOSED, null, null, false, false, true)))
        assertEquals(3, IpExposure.entries.map(RoomTexts::ip).toSet().size)
    }

    @Test
    fun `notices map to lines without losing the outcomes that matter`() {
        for (notice in Notice.entries) RoomTexts.notice(RoomEvent(notice, "x")) // none throws
        for (must in listOf(
            Notice.DELIVERED, Notice.NOT_SENT_DECLINED, Notice.DOES_NOT_FIT_RELAY, Notice.SEND_ABORTED, Notice.RECEIVE_ABORTED,
            Notice.SENDER_ABORTED, Notice.RECEIVER_ABORTED, Notice.SENT_UNCONFIRMED, Notice.KEY_VERIFIED,
            Notice.SAFETY_NUMBER, Notice.SAFETY_NUMBER_CHANGED, Notice.SAFETY_NUMBER_PEER_TOO_OLD, Notice.SAFETY_NUMBER_RENEWED,
        )) {
            assertTrue(RoomTexts.notice(RoomEvent(must)) != null, must.name)
        }
        // The number itself is in the line.
        assertEquals(true, RoomTexts.notice(RoomEvent(Notice.SAFETY_NUMBER, "123 456"))?.second)
        assertNull(RoomTexts.safetyNumber(null))
        assertEquals(R.string.room_safety_number to "123 456", RoomTexts.safetyNumber(SafetyNumber.Shown("123 456")))
        assertEquals(3, listOf(SafetyNumber.Shown("1"), SafetyNumber.PeerTooOld, SafetyNumber.Renewed).map { RoomTexts.safetyNumber(it)?.first }.toSet().size)
        // Chat and frame-level notices never become a line (they carry no text the user needs).
        assertNull(RoomTexts.notice(RoomEvent(Notice.CHAT_FRAME_REFUSED)))
        assertNull(RoomTexts.notice(RoomEvent(Notice.FRAME_REFUSED)))
    }

    @Test
    fun `sizes, token expiry and the policy behind the switches`() {
        assertEquals("0 B", RoomTexts.size(0))
        assertEquals("1023 B", RoomTexts.size(1023))
        assertEquals("1.0 KB", RoomTexts.size(1024))
        assertEquals("50.0 MB", RoomTexts.size(50L * 1024 * 1024))
        assertEquals("4.00 GB", RoomTexts.size(4L * 1024 * 1024 * 1024))

        assertEquals(1999999999L, RoomTexts.tokenExpiry("v2.0a1b2c3d.1999999999.${"a".repeat(64)}"))
        for (bad in listOf("", "abc.def", ".abc", "12x.abc", "9".repeat(13) + ".a", "1999999999.${"a".repeat(64)}")) assertNull(RoomTexts.tokenExpiry(bad), bad)

        assertEquals(LocalPolicy(), Prefs(secure = false).policy)
        // Tor mode switches WebRTC off whatever else is set.
        assertFalse(Prefs(tor = true).policy.webRtcAvailable)
        assertFalse(Prefs(tor = true, forceRelay = false, hideIp = false).policy.webRtcAvailable)
        assertEquals(LocalPolicy(forceWsRelay = true, hideIp = true, chat = false), Prefs(forceRelay = true, hideIp = true, chat = false).policy)
        // Screenshots are blocked and chat is offered unless the user says otherwise.
        assertTrue(Prefs().secure && Prefs().chat && !Prefs().tor && !Prefs().lock)
    }

    @Test
    fun `a share link survives being drawn as a QR code and read back`() {
        // Besides a fresh link, two that the single-code reader alone misreads
        // (a data run that looks like a finder pattern); see QrCodes.decode.
        val hard = listOf(
            "https://darkp2p.com/#bb51b080d0f4aa75882ab0d7d5c3fd06:N05Y6cSM9c3oaL8ujpLadyWwxEq0WBiIYzktC8Z-7g4",
            "323cee6a245ed248c1266ac7758892b0:7E7M98AraoTuEcQLH5jA1uEu2MuwltryTuVhsbJGh9w",
        )
        for (text in listOf(link.shareUrl, "$onion/#${link.fragment}", link.fragment) + hard) {
            val matrix = QrCodes.encode(text)
            // Drawn as it is on screen: dark on white, several pixels per module.
            val scale = 4
            val size = matrix.width * scale
            val pixels = IntArray(size * size) { i -> if (matrix[(i % size) / scale, (i / size) / scale]) 0xFF000000.toInt() else 0xFFFFFFFF.toInt() }
            assertEquals(text, QrCodes.decode(RGBLuminanceSource(size, size, pixels)))
            assertEquals(link.shareUrl.takeIf { text == it } ?: text, text)
        }
        // A picture with no code in it reads as nothing.
        assertNull(QrCodes.decode(RGBLuminanceSource(64, 64, IntArray(64 * 64) { 0xFFFFFFFF.toInt() })))
    }

    @Test
    fun `only text in the form the server issues is taken as a Pro token`() {
        val sig = "0123456789abcdef".repeat(4)
        val kid = "v2.0a1b2c3d"
        assertTrue(RoomTexts.isTokenShaped("$kid.1800000000.$sig"))
        assertTrue(RoomTexts.isTokenShaped("  ${kid.uppercase()}.1800000000.${sig.uppercase()}\n"))
        assertEquals(1_800_000_000L, RoomTexts.tokenExpiry("$kid.1800000000.$sig"))
        for (bad in listOf(
            "", " ", "not-a-real-token", sig, "1800000000", "$kid.1800000000.", "$kid..$sig", "$kid.1800000000.${sig.dropLast(1)}",
            "$kid.1800000000.${sig}0", "$kid.1800000000.${"g".repeat(64)}", "$kid.1234567890123.$sig", "$kid.1800000000.$sig.$sig",
            "$kid.18000 00000.$sig", "1800000000.$sig", "v3.0a1b2c3d.1800000000.$sig", "v2.0a1b2c3.1800000000.$sig",
        )) {
            assertFalse(RoomTexts.isTokenShaped(bad), bad)
        }
    }

    @Test
    fun `a missing Orbot is explained by what made Tor necessary`() {
        assertEquals(R.string.tor_needs_orbot, RoomTexts.orbotMissing(onionRoom = true))
        assertEquals(R.string.tor_setting_needs_orbot, RoomTexts.orbotMissing(onionRoom = false))
        assertNotEquals(RoomTexts.orbotMissing(onionRoom = true), RoomTexts.orbotMissing(onionRoom = false))
    }

    @Test
    fun `flipping a privacy switch in an open room says so when it does not simply apply`() {
        fun ready(transport: Transport, ip: IpExposure) = RoomState.Ready(transport, ip, 50, 40, false, false, false)
        val exposedRelay = ready(Transport.WS_RELAY, IpExposure.EXPOSED)
        val maskedRelay = ready(Transport.WS_RELAY, IpExposure.MASKED)
        val direct = ready(Transport.DIRECT, IpExposure.EXPOSED)

        // Hiding the address after it was seen cannot take that back.
        assertEquals(R.string.room_hide_ip_late, RoomTexts.policyNotice(Prefs(), Prefs(hideIp = true), exposedRelay))
        assertEquals(R.string.room_hide_ip_late, RoomTexts.policyNotice(Prefs(), Prefs(hideIp = true), direct))
        assertNull(RoomTexts.policyNotice(Prefs(), Prefs(hideIp = true), maskedRelay))

        // Dropping the last reason to stay on the relay pairs again for a direct connection.
        assertEquals(R.string.room_reconnect_direct, RoomTexts.policyNotice(Prefs(forceRelay = true), Prefs(), maskedRelay))
        assertEquals(R.string.room_reconnect_direct, RoomTexts.policyNotice(Prefs(hideIp = true), Prefs(), maskedRelay))
        assertNull(RoomTexts.policyNotice(Prefs(forceRelay = true, hideIp = true), Prefs(hideIp = true), maskedRelay))
        assertNull(RoomTexts.policyNotice(Prefs(forceRelay = true, hideIp = true), Prefs(forceRelay = true), maskedRelay))
        // On the relay only because WebRTC failed: nothing was holding it there.
        assertNull(RoomTexts.policyNotice(Prefs(), Prefs(chat = false), exposedRelay))

        // Turning the relay on, any change outside a ready room, and Tor mode need no words.
        assertNull(RoomTexts.policyNotice(Prefs(), Prefs(forceRelay = true), direct))
        assertNull(RoomTexts.policyNotice(Prefs(), Prefs(hideIp = true), RoomState.WaitingForPeer))
        assertNull(RoomTexts.policyNotice(Prefs(), Prefs(hideIp = true), null))
        assertNull(RoomTexts.policyNotice(Prefs(forceRelay = true), Prefs(tor = true), maskedRelay))
    }

    @Test
    fun `the local-network permission is offered only where it would turn a relay into a direct connection`() {
        fun ready(transport: Transport, sameNetwork: Boolean) = RoomState.Ready(transport, IpExposure.EXPOSED, 50, 40, false, false, false, relayedOnSameNetwork = sameNetwork)
        val stuck = ready(Transport.WS_RELAY, sameNetwork = true)
        val sdk = RoomTexts.LOCAL_NETWORK_ENFORCED_SDK

        assertTrue(RoomTexts.offersLocalNetwork(stuck, sdk, granted = false, transferring = false))
        assertTrue(RoomTexts.offersLocalNetwork(ready(Transport.TURN, sameNetwork = true), sdk + 1, granted = false, transferring = false))
        // Not on the same network (or it could not be told): the relay has another cause.
        assertFalse(RoomTexts.offersLocalNetwork(ready(Transport.WS_RELAY, sameNetwork = false), sdk, granted = false, transferring = false))
        // An Android release that does not enforce the permission never sees the offer.
        assertFalse(RoomTexts.offersLocalNetwork(stuck, sdk - 1, granted = false, transferring = false))
        assertFalse(RoomTexts.offersLocalNetwork(stuck, 29, granted = false, transferring = false))
        // Already granted: asking again changes nothing.
        assertFalse(RoomTexts.offersLocalNetwork(stuck, sdk, granted = true, transferring = false))
        // Connecting again would end a transfer in progress.
        assertFalse(RoomTexts.offersLocalNetwork(stuck, sdk, granted = false, transferring = true))
        // Only a ready room.
        assertFalse(RoomTexts.offersLocalNetwork(RoomState.WaitingForPeer, sdk, granted = false, transferring = false))
        assertFalse(RoomTexts.offersLocalNetwork(null, sdk, granted = false, transferring = false))
    }

    @Test
    fun `on a relay an active VPN is named first, and the local-network banner only without one`() {
        fun ready(transport: Transport, sameNetwork: Boolean = true) = RoomState.Ready(transport, IpExposure.EXPOSED, 50, 40, false, false, false, relayedOnSameNetwork = sameNetwork)
        val relayed = ready(Transport.WS_RELAY)
        val sdk = RoomTexts.LOCAL_NETWORK_ENFORCED_SDK
        fun hint(state: RoomState?, prefs: Prefs = Prefs(), webRtc: Boolean = true, vpn: Boolean, granted: Boolean = false, transferring: Boolean = false) =
            RoomTexts.relayHint(state, prefs, webRtc, vpn, sdk, granted, transferring)

        // A VPN wins over the permission banner, whatever the permission's state, and even mid-transfer (it is only text).
        assertEquals(RoomTexts.RelayHint.VPN, hint(relayed, vpn = true))
        assertEquals(RoomTexts.RelayHint.VPN, hint(relayed, vpn = true, granted = true))
        assertEquals(RoomTexts.RelayHint.VPN, hint(relayed, vpn = true, transferring = true))
        assertEquals(RoomTexts.RelayHint.VPN, hint(ready(Transport.WS_RELAY, sameNetwork = false), vpn = true))
        assertEquals(RoomTexts.RelayHint.VPN, hint(ready(Transport.TURN), vpn = true))

        // Without one, exactly the existing local-network behaviour.
        assertEquals(RoomTexts.RelayHint.LOCAL_NETWORK, hint(relayed, vpn = false))
        assertEquals(RoomTexts.RelayHint.NONE, hint(relayed, vpn = false, granted = true))
        assertEquals(RoomTexts.RelayHint.NONE, hint(relayed, vpn = false, transferring = true))
        assertEquals(RoomTexts.RelayHint.NONE, hint(ready(Transport.WS_RELAY, sameNetwork = false), vpn = false))

        // Nothing to say when connected directly, outside a ready room, in Tor mode, without WebRTC in the build,
        // or when the relay is what the user asked for.
        for (vpn in listOf(true, false)) {
            assertEquals(RoomTexts.RelayHint.NONE, hint(ready(Transport.DIRECT), vpn = vpn))
            assertEquals(RoomTexts.RelayHint.NONE, hint(RoomState.WaitingForPeer, vpn = vpn))
            assertEquals(RoomTexts.RelayHint.NONE, hint(null, vpn = vpn))
            assertEquals(RoomTexts.RelayHint.NONE, hint(relayed, Prefs(tor = true), vpn = vpn))
            assertEquals(RoomTexts.RelayHint.NONE, hint(relayed, webRtc = false, vpn = vpn))
            assertEquals(RoomTexts.RelayHint.NONE, hint(relayed, Prefs(forceRelay = true), vpn = vpn))
            assertEquals(RoomTexts.RelayHint.NONE, hint(relayed, Prefs(hideIp = true), vpn = vpn))
        }
    }

    @Test
    fun `an onion drop's token is long, URL-safe, fresh every time and accepted by the server`() {
        val tokens = List(50) { OnionDrop.newToken() }
        assertEquals(50, tokens.toSet().size)
        for (token in tokens) {
            assertEquals(43, token.length) // 256 bits, base64url without padding
            assertTrue(token.all { it.isLetterOrDigit() || it == '-' || it == '_' }, token)
            assertTrue(token.length >= com.darkp2p.transport.FileDropServer.MIN_TOKEN_LENGTH)
        }
    }
}