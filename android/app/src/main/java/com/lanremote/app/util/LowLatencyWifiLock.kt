package com.lanremote.app.util

import android.content.Context
import android.net.wifi.WifiManager

/**
 * Holds a `WIFI_MODE_FULL_LOW_LATENCY` lock during active streaming to suppress
 * Wi-Fi power-save sleep/DTIM spikes (which otherwise add 20-100ms jitter).
 */
class LowLatencyWifiLock(context: Context, tag: String) {
    private val lock: WifiManager.WifiLock? = try {
        val wm = context.applicationContext.getSystemService(Context.WIFI_SERVICE) as WifiManager
        wm.createWifiLock(WifiManager.WIFI_MODE_FULL_LOW_LATENCY, tag).apply {
            setReferenceCounted(false)
        }
    } catch (_: Exception) {
        null
    }

    fun acquire() {
        runCatching {
            if (lock?.isHeld == false) {
                lock.acquire()
            }
        }
    }

    fun release() {
        runCatching {
            if (lock?.isHeld == true) {
                lock.release()
            }
        }
    }
}
