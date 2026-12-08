package com.domo.led.connect

import android.content.Context
import android.net.wifi.WifiManager
import android.util.Log
import com.domo.led.Librespot

/**
 * Advertises the TV over zeroconf and runs the Connect session once the Spotify app selects it.
 * The credentials come from that handshake; OAuth tokens are rejected by login5, so there is no
 * server token here. The loop re-advertises when the session drops.
 */
class SpotifyConnect private constructor(
    private val context: Context,
    private val listener: Listener,
) {
    interface Listener {
        fun onFailure(message: String)
        fun onConnected()
    }

    @Volatile private var running = false
    private var worker: Thread? = null
    private var multicastLock: WifiManager.MulticastLock? = null

    fun start() {
        if (worker != null) return
        running = true
        acquireMulticast()
        worker = Thread(::run, "spotify-connect").apply {
            isDaemon = true
            start()
        }
    }

    fun stop() {
        running = false
        worker?.interrupt()
        worker = null
        Librespot.stop()
        releaseMulticast()
    }

    // Wi-Fi drops multicast for apps that do not hold a lock, so the phone never sees the device.
    private fun acquireMulticast() {
        if (multicastLock != null) return
        val wifi = context.getSystemService(WifiManager::class.java) ?: return
        multicastLock = wifi.createMulticastLock("domoled-discovery").apply {
            setReferenceCounted(false)
            acquire()
        }
    }

    private fun releaseMulticast() {
        multicastLock?.release()
        multicastLock = null
    }

    private fun run() {
        try {
            if (!Librespot.available) {
                listener.onFailure(NATIVE_REASON)
                return
            }
            var backoffMs = MIN_BACKOFF_MS
            var lastReason: String? = null
            while (running) {
                if (!Librespot.isAlive()) {
                    val failure = Librespot.failure()
                    if (failure != null) {
                        listener.onFailure(failure)
                        running = false
                        return
                    }
                    val error = Librespot.start(DEVICE_NAME, context.cacheDir.absolutePath)
                    if (!running) return
                    if (error != null) {
                        val reason = startReason(error)
                        if (reason != lastReason) {
                            lastReason = reason
                            listener.onFailure(reason)
                        }
                        Thread.sleep(backoffMs)
                        backoffMs = minOf(backoffMs * 2, MAX_BACKOFF_MS)
                        continue
                    }
                    backoffMs = MIN_BACKOFF_MS
                    lastReason = null
                    listener.onConnected()
                }
                Thread.sleep(REFRESH_MS)
            }
        } catch (interrupted: InterruptedException) {
            // stop() asked for it.
        } finally {
            Librespot.stop()
        }
    }

    companion object {
        /** The name the phone lists. Documented in docs/firetv.md. */
        const val DEVICE_NAME = "DomoLED TV"

        private const val TAG = "SpotifyConnect"
        private const val REFRESH_MS = 10_000L
        private const val MIN_BACKOFF_MS = 2_000L
        private const val MAX_BACKOFF_MS = 60_000L

        private const val PREMIUM_REASON = "Spotify Premium is needed to play on the TV."
        private const val NATIVE_REASON = "The TV player hit an unexpected error."

        // The native error text is librespot's: it is logged here, and only its Premium refusal is mapped.
        private fun startReason(error: String): String {
            Log.w(TAG, "native player could not start: $error")
            return if (error.contains("premium", ignoreCase = true)) PREMIUM_REASON else NATIVE_REASON
        }

        fun create(context: Context, listener: Listener) =
            SpotifyConnect(context.applicationContext, listener)
    }
}
