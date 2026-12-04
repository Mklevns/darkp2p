package com.darkp2p.protocol

import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNotEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** The safety number (Sas): the web client's vectors, and the room machine's commit-reveal handshake. */
class SasTest {
    private val key = ByteArray(32) { (it * 7 + 3).toByte() }
    private val relay = LocalPolicy(forceWsRelay = true)

    @Test
    fun `web vectors - commitments, numbers and the page's hello and hello-ack`() {
        val vectors = Vectors.list("sas")
        assertTrue(vectors.size >= 8)
        for (v in vectors) {
            val name = v.str("name")
            val initSas = v.hex("initSasNonce")
            val respSas = v.hex("respSasNonce")
            assertContentEquals(v.hex("initCommit"), Sas.commit(initSas), name)
            assertContentEquals(v.hex("respCommit"), Sas.commit(respSas), name)
            assertTrue(Sas.opens(v.hex("initCommit"), initSas), name)
            assertFalse(Sas.opens(v.hex("initCommit"), respSas), name)
            val nonces = SessionNonces(v.hex("initNonce"), v.hex("respNonce"))
            RoomKey(v.hex("roomKey")).use { room ->
                assertEquals(v.str("number"), Sas.number(room, v.str("roomId"), nonces, initSas, respSas), name)
                // Swapping the roles changes the number.
                assertNotEquals(v.str("number"), Sas.number(room, v.str("roomId"), nonces, respSas, initSas), name)
            }
            // The same JSON text the page sends, and the page's text decodes to the same values.
            assertEquals(v.str("initHello"), Ctrl.hello(v.hex("initNonce"), listOf(Capabilities.SAS), Sas.commit(initSas)), name)
            assertEquals(v.str("initHelloAck"), Ctrl.helloAck(initSas), name)
            val hello = assertIs<Ctrl.Hello>(Ctrl.decode(v.str("initHello").toByteArray()))
            assertTrue(Capabilities.SAS in hello.caps)
            assertContentEquals(v.hex("initCommit"), Base64Url.decode(hello.sasCommit!!))
            val ack = assertIs<Ctrl.HelloAck>(Ctrl.decode(v.str("initHelloAck").toByteArray()))
            assertContentEquals(initSas, Base64Url.decode(ack.sasNonce!!))
        }
    }

    @Test
    fun `the number is six digits in two groups and the room ID counts, in any case`() {
        val nonces = SessionNonces(ByteArray(32) { 1 }, ByteArray(32) { 2 })
        RoomKey(key).use { room ->
            val a = Sas.number(room, "a1b2c3d4e5f60718293a4b5c6d7e8f90", nonces, ByteArray(32) { 3 }, ByteArray(32) { 4 })
            assertTrue(Regex("^\\d{3} \\d{3}$").matches(a), a)
            assertEquals(a, Sas.number(room, "A1B2C3D4E5F60718293A4B5C6D7E8F90", nonces, ByteArray(32) { 3 }, ByteArray(32) { 4 }))
            assertNotEquals(a, Sas.number(room, "a1b2c3d4e5f60718293a4b5c6d7e8f91", nonces, ByteArray(32) { 3 }, ByteArray(32) { 4 }))
        }
    }

    @Test
    fun `older messages still decode - no sasCommit, no sasNonce`() {
        assertEquals(Ctrl.HelloAck(null), Ctrl.decode("""{"type":"hello-ack","v":3}""".toByteArray()))
        assertEquals(Ctrl.HelloAck(null), Ctrl.decode("""{"type":"hello-ack","v":3,"sasNonce":7}""".toByteArray()))
        assertNull(assertIs<Ctrl.Hello>(Ctrl.decode("""{"type":"hello","v":3,"nonce":"x"}""".toByteArray())).sasCommit)
        assertEquals("""{"type":"hello-ack","v":3}""", Ctrl.helloAck())
    }

    private fun pair(policy: LocalPolicy, seed: Long = 1, setup: World.() -> Unit = {}): Triple<World, Peer, Peer> {
        val world = World(seed)
        world.setup()
        val a = world.peer("a", key, policy)
        val b = world.peer("b", key, policy)
        a.start(); world.run()
        b.start(); world.run()
        return Triple(world, a, b)
    }

    private fun number(p: Peer): SafetyNumber? = assertIs<RoomState.Ready>(p.state).safetyNumber

    @Test
    fun `two peers show the same number, over the relay and directly`() {
        val seen = HashSet<String>()
        for ((i, policy) in listOf(LocalPolicy(), relay, LocalPolicy(chat = false)).withIndex()) {
            val (_, a, b) = pair(policy, seed = 10L * (i + 1))
            val na = assertIs<SafetyNumber.Shown>(number(a))
            assertEquals(na, number(b))
            assertTrue(a.notices.any { it.notice == Notice.SAFETY_NUMBER && it.detail == na.digits })
            assertTrue(b.notices.any { it.notice == Notice.SAFETY_NUMBER && it.detail == na.digits })
            seen += na.digits
        }
        // Different nonces (seeds) each time: the rooms got different numbers.
        assertEquals(3, seen.size)
    }

    /** Decrypts, edits and re-encrypts hello and hello-ack frames on the relay, as a server that has the link could. */
    private class Rewriter(keyBytes: ByteArray, val editHello: (Role, JsonValue.Obj) -> JsonValue.Obj, val editAck: (Role, JsonValue.Obj) -> JsonValue.Obj) {
        val room = RoomKey(keyBytes)
        val nonces = HashMap<Role, ByteArray>()

        fun rewrite(bytes: ByteArray): ByteArray {
            for (role in Role.entries) {
                val decoded = try {
                    FrameCodec.decode(bytes, role) { id, type, _ ->
                        if (type == FrameType.HELLO) FrameKeys.hello(room, id) else FrameKeys.transfer(room, id, session() ?: throw FrameError.Stale())
                    }
                } catch (e: FrameError) {
                    continue
                }
                if (decoded.seq != 0L) return bytes
                val obj = Json.parse(decoded.payload) as? JsonValue.Obj ?: return bytes
                val edited = when (obj["type"]?.stringOrNull) {
                    "hello" -> {
                        nonces[role] = Base64Url.decode(obj["nonce"]!!.stringOrNull!!)!!
                        editHello(role, obj)
                    }
                    "hello-ack" -> editAck(role, obj)
                    else -> return bytes
                }
                val key = if (decoded.type == FrameType.HELLO) FrameKeys.hello(room, decoded.transferId) else FrameKeys.transfer(room, decoded.transferId, session()!!)
                return FrameCodec.encode(decoded.type, role, decoded.transferId, 0, Json.stringify(edited).toByteArray(), key, ByteArray(12) { 9 })
            }
            return bytes
        }

        private fun session(): SessionNonces? {
            val init = nonces[Role.INITIATOR] ?: return null
            val resp = nonces[Role.RESPONDER] ?: return null
            return SessionNonces(init, resp)
        }
    }

    private fun JsonValue.Obj.with(key: String, value: JsonValue?): JsonValue.Obj {
        val map = LinkedHashMap(fields)
        if (value == null) map.remove(key) else map[key] = value
        return JsonValue.Obj(map)
    }

    @Test
    fun `a revealed nonce that breaks the commitment fails the session, and it stays failed`() {
        val rewriter = Rewriter(key, { _, o -> o }, { role, o -> if (role == Role.INITIATOR) o.with("sasNonce", Json.str(Base64Url.encode(ByteArray(32) { 5 }))) else o })
        val (world, a, b) = pair(relay) { server.tamper = rewriter::rewrite }
        // The side that received the bad reveal refuses the session.
        val (victim, other) = if (a.has(Notice.SAFETY_CHECK_FAILED)) a to b else b to a
        assertEquals(RoomState.SafetyCheckFailed, victim.state)
        assertFalse(victim.machine.canSend)
        assertFalse(other.has(Notice.SAFETY_CHECK_FAILED))
        // Nothing the peer sends afterwards clears it.
        other.send("f", ByteArray(1000)); world.run()
        world.advance(60_000)
        assertEquals(RoomState.SafetyCheckFailed, victim.state)
        assertTrue(victim.committed.isEmpty())
    }

    @Test
    fun `a peer without the extension gets no number, and nothing of it is required`() {
        // What an older client sends: no caps, no sasCommit, no sasNonce.
        val strip: (Role, JsonValue.Obj) -> JsonValue.Obj = { role, o -> if (role == Role.RESPONDER) o.with("caps", null).with("sasCommit", null).with("sasNonce", null) else o }
        val rewriter = Rewriter(key, strip, strip)
        val (world, a, b) = pair(relay) { server.tamper = rewriter::rewrite }
        // The initiator sees an old peer; the old peer never got a reveal to use either.
        val (initiator, responder) = if (a.machine.state.let { it is RoomState.Ready && it.safetyNumber == SafetyNumber.PeerTooOld }) a to b else b to a
        assertEquals(SafetyNumber.PeerTooOld, number(initiator))
        assertTrue(initiator.has(Notice.SAFETY_NUMBER_PEER_TOO_OLD))
        assertTrue(number(responder) !is SafetyNumber.Shown)
        // Files still go both ways.
        initiator.send("f", ByteArray(20_000) { it.toByte() }); world.run()
        assertEquals(1, responder.committed.size)
    }

    @Test
    fun `a reveal is never sent before the peer's commitment`() {
        data class Ack(val from: Role, val reveals: Boolean, val afterPeerHello: Boolean)
        val acks = ArrayList<Ack>()
        val seenHello = HashSet<Role>()
        val rewriter = Rewriter(
            key,
            { role, o -> seenHello += role; o },
            { role, o -> acks += Ack(role, o["sasNonce"] != null, role.peer in seenHello); o },
        )
        val (_, a, b) = pair(relay) { server.tamper = rewriter::rewrite }
        assertIs<SafetyNumber.Shown>(number(a))
        assertTrue(acks.any { it.reveals })
        assertTrue(acks.filter { it.reveals }.all { it.afterPeerHello })
        val revealing = acks.filter { it.reveals }.map { it.from }
        assertEquals(revealing.toSet().size, revealing.size, "each side reveals once")
    }
}
