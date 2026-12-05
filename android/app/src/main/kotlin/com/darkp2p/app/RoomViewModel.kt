package com.darkp2p.app

import android.annotation.SuppressLint
import android.app.Application
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.net.Uri
import android.os.IBinder
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import com.darkp2p.protocol.RoomLink
import com.darkp2p.service.DarkP2PService
import com.darkp2p.service.FileSource
import com.darkp2p.service.RoomController
import com.darkp2p.service.SaveTarget
import com.darkp2p.storage.ClaimEvent
import com.darkp2p.storage.ClaimWorker
import com.darkp2p.storage.StoredClaim
import com.darkp2p.transport.CheckoutResult
import com.darkp2p.transport.NetworkProfile
import com.darkp2p.transport.Orbot
import com.darkp2p.transport.ProTier
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withTimeoutOrNull
import java.security.SecureRandom

enum class Screen { HOME, ROOM, SETTINGS, PRO, SCANNER, DROP }

/**
 * A room link waiting for the user's yes. [otherServer]: the link is for a server
 * other than the default one. Otherwise it came from another app, which must not
 * be able to put the user in a room of its choosing without asking.
 */
data class JoinRequest(val link: RoomLink, val otherServer: Boolean)

/** The app's state above any one screen: which room is open, what is waiting to be sent, what the Pro screen shows. */
class RoomViewModel(app: Application) : AndroidViewModel(app) {
    val graph: AppGraph = (app as DarkP2PApp).graph
    private val context: Context get() = getApplication()

    var screen by mutableStateOf(Screen.HOME)

    /** The onion file drop: one file under a throwaway .onion link. It ends with this object. */
    val drop = OnionDrop(app, viewModelScope)

    /** A message for the user (a string resource), shown once. */
    var message by mutableStateOf<Int?>(null)

    /** A link waiting for the user's yes: one for another server, or one another app opened. */
    var confirm by mutableStateOf<JoinRequest?>(null)
        private set

    var link by mutableStateOf<RoomLink?>(null)
        private set

    private val _controller = MutableStateFlow<RoomController?>(null)
    val controller: StateFlow<RoomController?> get() = _controller

    /** What happened in the room, newest last: (text, file name or null). */
    val activity = mutableStateListOf<Pair<Int, String?>>()

    /**
     * Files another app shared, opened already so they stay readable. They go to
     * a room only when the user says so ([sendWaitingShares]): an app cannot send
     * files anywhere by sharing them. At most [MAX_WAITING_SHARES].
     */
    val waitingShares = mutableStateListOf<FileSource>()

    // ---- Pro ----
    var pendingClaim by mutableStateOf<StoredClaim?>(null)
        private set
    var savedToken by mutableStateOf<String?>(null)
        private set

    /** A payment link that could not be opened (Tor mode without Tor Browser), offered for copying. */
    var invoiceToCopy by mutableStateOf<String?>(null)

    // The bound service, for as long as a room is open. It is the app's own service and is
    // let go as soon as the room ends (onRoomGone, leaveRoom, onCleared), so nothing outlives it.
    @SuppressLint("StaticFieldLeak")
    private var service: DarkP2PService? = null
    private var connection: ServiceConnection? = null
    private var roomJobs: Job? = null
    private var joining = false

    init {
        viewModelScope.launch {
            graph.claimEvents.collect { event ->
                message = when (event) {
                    is ClaimEvent.TokenSaved -> R.string.pro_token_saved
                    ClaimEvent.PartiallyPaid -> R.string.pro_partial
                    is ClaimEvent.Expired -> if (event.hadPaymentId) R.string.pro_expired else null
                    ClaimEvent.NoCheckoutRecord -> R.string.pro_no_record
                }
                refreshPro()
            }
        }
        refreshPro()
        // A claim from an earlier run: poll while the app is open, as the web page does.
        viewModelScope.launch { graph.claims.pollInForeground() }
    }

    /** The server the Pro screen is about: the open room's, else the default one. */
    val proOrigin: String get() = link?.origin ?: DEFAULT_ORIGIN

    fun refreshPro() {
        viewModelScope.launch {
            pendingClaim = graph.vault.pendingClaim()
            savedToken = graph.vault.token(proOrigin)
        }
    }

    // ---- Links ----

    /**
     * Acts on a link, a scanned code or pasted text. Returns false if it was none of those.
     *
     * [fromOtherApp]: the link came in an intent, which any app on the device can
     * send. Its room is then joined only once the user says yes.
     */
    fun open(text: String?, fromOtherApp: Boolean = false): Boolean {
        val intakes = LinkIntake.parse(text)
        for (intake in intakes) {
            when (intake) {
                is Intake.PaymentReturn -> onPaymentId(intake.paymentId, fromOtherApp)
                is Intake.Room -> when {
                    intake.trusted && !fromOtherApp -> join(intake.link)
                    // A question on screen keeps its own link: a later one does not take its place
                    // behind the user's back (both could name the same server).
                    confirm != null -> Unit
                    else -> confirm = JoinRequest(intake.link, otherServer = !intake.trusted)
                }
                Intake.Nothing -> Unit
            }
        }
        return intakes.isNotEmpty()
    }

    fun confirmJoin(yes: Boolean) {
        // Another join is under way: the question stays until it can be answered.
        if (yes && joining) return
        val pending = confirm
        confirm = null
        if (yes && pending != null) join(pending.link)
    }

    fun createRoom() = join(RoomLink.generate(DEFAULT_ORIGIN, SecureRandom()))

    // ---- Room ----

    private suspend fun resolveProfile(target: RoomLink): NetworkProfile? {
        if (!graph.settings.prefs.value.tor && !target.isOnion) return NetworkProfile.Clearnet
        if (!Orbot.isInstalled(context)) {
            message = RoomTexts.orbotMissing(onionRoom = target.isOnion)
            return null
        }
        Orbot.requestStart(context)
        val on = withTimeoutOrNull(20_000) { Orbot.status(context).first { it is Orbot.Status.On } } as? Orbot.Status.On
        on?.let { graph.orbotPort = it.socksPort }
        // A fresh value per room: rooms do not share a Tor circuit.
        val isolation = ByteArray(12).also(SecureRandom()::nextBytes).joinToString("") { "%02x".format(it) }
        val profile = Orbot.profile(graph.orbotPort, isolation)
        if (profile == null) message = R.string.tor_unavailable
        return profile
    }

    private suspend fun bind(): DarkP2PService {
        service?.let { return it }
        val intent = Intent(context, DarkP2PService::class.java)
        context.startForegroundService(intent)
        val bound = CompletableDeferred<DarkP2PService>()
        val conn = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName, binder: IBinder) {
                bound.complete((binder as DarkP2PService.LocalBinder).service)
            }

            override fun onServiceDisconnected(name: ComponentName) {
                onRoomGone()
            }
        }
        connection = conn
        context.bindService(intent, conn, Context.BIND_AUTO_CREATE)
        return bound.await().also { service = it }
    }

    fun join(target: RoomLink) {
        if (joining) return
        joining = true
        viewModelScope.launch {
            try {
                val profile = resolveProfile(target) ?: return@launch
                leaveRoom()
                val prefs = graph.settings.prefs.value
                val token = graph.vault.token(target.origin).orEmpty()
                val svc = bind()
                val room = svc.join(target, profile, prefs.policy, token, graph.vault) {
                    // Like the page: give a pending token claim a moment before joining, never long.
                    withTimeoutOrNull(5_000) { graph.claims.attemptOnce() }
                }
                link = target
                _controller.value = room
                activity.clear()
                localNetworkDenied = false
                screen = Screen.ROOM
                roomJobs = viewModelScope.launch {
                    launch {
                        room.notices.collect { event -> RoomTexts.notice(event)?.let { (text, named) -> log(text, event.detail.takeIf { named }) } }
                    }
                    launch { room.saved.collect { log(R.string.room_saved, it) } }
                    // The service left the room by itself (idle, or Android's time limit).
                    launch { svc.controller.first { it !== room }.let { onRoomGone() } }
                }
                refreshPro()
            } finally {
                joining = false
            }
        }
    }

    private fun log(text: Int, name: String?) {
        activity += text to name
        while (activity.size > 100) activity.removeAt(0)
    }

    private fun onRoomGone() {
        roomJobs?.cancel()
        roomJobs = null
        _controller.value = null
        link = null
        service = null
        connection?.let { runCatching { context.unbindService(it) } }
        connection = null
        if (screen == Screen.ROOM) screen = Screen.HOME
    }

    private fun leaveRoom() {
        roomJobs?.cancel()
        roomJobs = null
        _controller.value = null
        link = null
        service?.leave()
        service = null
        connection?.let { runCatching { context.unbindService(it) } }
        connection = null
    }

    fun leave() {
        leaveRoom()
        screen = Screen.HOME
    }

    /**
     * Files to send. Each is opened now. Files the user picked in the app go to the
     * open room; files [fromOtherApp] wait in [waitingShares] until the user sends them.
     */
    fun send(uris: List<Uri>, fromOtherApp: Boolean = false) {
        viewModelScope.launch {
            // One batch at a time, in the order given: files keep their order, and the
            // cap below counts every file that is already waiting.
            intakeLock.withLock {
                val generation = sharesGeneration
                for (uri in uris) {
                    if ((fromOtherApp || _controller.value == null) && waitingShares.size >= MAX_WAITING_SHARES) {
                        message = R.string.shared_too_many
                        break
                    }
                    val source = runCatching { graph.store.source(uri) }.getOrNull()
                    if (source == null) {
                        log(R.string.notice_open_failed, uri.lastPathSegment?.takeLast(40))
                        continue
                    }
                    // The user discarded the waiting files while this one was opening: it goes too.
                    if (sharesGeneration != generation) {
                        runCatching { source.close() }
                        break
                    }
                    // The room as it is now: it may have changed while the file was opening.
                    val room = _controller.value
                    if (room != null && !fromOtherApp) room.enqueue(source) else waitingShares += source
                }
            }
        }
    }

    // Serializes send(); sharesGeneration counts discards, so a file still opening is not kept after one.
    private val intakeLock = Mutex()
    private var sharesGeneration = 0

    /** The user said yes: the shared files go to the open room, in the order they came. */
    fun sendWaitingShares() {
        val room = _controller.value ?: return
        waitingShares.toList().also { waitingShares.clear() }.forEach(room::enqueue)
    }

    /** The user said no: the shared files are let go and never sent, nor any still opening. */
    fun discardWaitingShares() {
        sharesGeneration += 1
        waitingShares.toList().also { waitingShares.clear() }.forEach { runCatching { it.close() } }
    }

    /** More files were shared at once than can wait: the rest were not taken. */
    fun onSharesCut() {
        message = R.string.shared_cut
    }

    /**
     * A link or share that arrived while the app was locked, kept here so that it
     * outlives the activity being recreated; the activity acts on it after unlock.
     */
    var heldIntent: Intent? = null

    fun accept(target: SaveTarget) = _controller.value?.accept(target)

    /** Applies changed settings to the open room. */
    fun applyPrefs(change: (Prefs) -> Prefs) {
        val before = graph.settings.prefs.value
        graph.settings.update(change)
        val after = graph.settings.prefs.value
        val room = _controller.value ?: return
        RoomTexts.policyNotice(before, after, room.room.value.state)?.let { message = it }
        room.setPolicy(after.policy)
    }

    // ---- Pro ----

    fun checkout(tier: ProTier) {
        viewModelScope.launch {
            invoiceToCopy = null
            when (val result = graph.claims.checkout(proOrigin, tier)) {
                is CheckoutResult.Created -> {
                    ClaimWorker.schedule(context)
                    val tor = graph.settings.prefs.value.tor || link?.isOnion == true
                    if (!CheckoutLauncher.open(context, result.invoiceUrl, tor)) {
                        invoiceToCopy = result.invoiceUrl
                        message = R.string.pro_checkout_tor
                    }
                    viewModelScope.launch { graph.claims.pollInForeground() }
                }
                CheckoutResult.RateLimited -> message = R.string.pro_checkout_rate
                CheckoutResult.Unavailable -> message = R.string.pro_checkout_unavailable
            }
            refreshPro()
        }
    }

    /** A payment ID from the payment provider's return link, or typed in by the buyer. */
    /**
     * A payment ID, typed on the Pro screen or in a payment return link. A link from
     * another app ([fromOtherApp]) only fills in a missing ID and never replaces one the
     * claim already has: any app can send such a link, and a wrong ID would stop the
     * real payment being collected. Typing it on the Pro screen can always change it.
     */
    fun onPaymentId(paymentId: String, fromOtherApp: Boolean = false) {
        viewModelScope.launch {
            val known = graph.vault.pendingClaim()?.claim?.paymentId
            if (fromOtherApp && known != null && known != paymentId.trim()) {
                message = R.string.pro_payment_id_kept
                return@launch
            }
            if (graph.claims.onPaymentReturn(paymentId.trim())) {
                ClaimWorker.schedule(context)
                screen = Screen.PRO
                launch { graph.claims.pollInForeground() }
            } else if (graph.vault.pendingClaim() != null) {
                message = R.string.pro_payment_id_bad
            }
            refreshPro()
        }
    }

    fun saveToken(token: String) {
        if (!RoomTexts.isTokenShaped(token)) {
            message = R.string.pro_token_bad
            return
        }
        viewModelScope.launch {
            graph.vault.setToken(proOrigin, token)
            _controller.value?.setToken(token.trim())
            refreshPro()
        }
    }

    /** Whether a VPN is this app's network, as of the last look. */
    var vpnActive by mutableStateOf(false)
        private set

    /** Looks again: when the app comes back to the front, and when a room settles on a transport. */
    fun refreshNetwork() {
        vpnActive = ActiveNetwork.isVpn(context)
    }

    /** The user said no to the local-network permission in this room: say what that means instead of offering it again. */
    var localNetworkDenied by mutableStateOf(false)
        private set

    /**
     * The answer to the local-network permission the room offered. With it, the room
     * pairs again in place so both sides try a direct connection once more (the
     * signaling has no renegotiation of a running connection). Without it, the relay
     * connection is left exactly as it is.
     */
    fun onLocalNetworkPermission(granted: Boolean) {
        if (!granted) {
            localNetworkDenied = true
            return
        }
        localNetworkDenied = false
        message = R.string.room_lan_reconnecting
        _controller.value?.reconnect()
    }

    /** Forgets the token saved for [proOrigin]; an open room stops offering it. */
    fun removeToken() {
        viewModelScope.launch {
            graph.vault.setToken(proOrigin, null)
            _controller.value?.setToken("")
            refreshPro()
        }
    }

    override fun onCleared() {
        drop.stop()
        // The room lives in the service and outlives this object; only the binding goes.
        connection?.let { runCatching { context.unbindService(it) } }
        connection = null
        service = null
        waitingShares.forEach { runCatching { it.close() } }
    }

    companion object {
        /** Shared files that can wait for the user's yes at once; more are refused. */
        const val MAX_WAITING_SHARES = 50
    }
}
