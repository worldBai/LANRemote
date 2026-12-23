package com.lanremote.app.util

import android.content.Context
import android.net.wifi.WifiManager

/**
 * Holds a Wi-Fi `MulticastLock` while mDNS discovery or host advertising is active.
 */
class MulticastLockHelper(context: Context) {
    private val lock: WifiManager.MulticastLock? = try {
        val wm = context.applicationContext.getSystemService(Context.WIFI_SERVICE) as WifiManager
        wm.createMulticastLock("lanremote_mdns").apply {
            setReferenceCounted(false)
        }
    } catch (_: Exception) {
        null
    }

    fun acquire() {
        try {
            if (lock?.isHeld == false) {
                lock.acquire()
            }
        } catch (_: Exception) {
        }
    }

    fun release() {
        try {
            if (lock?.isHeld == true) {
                lock.release()
            }
        } catch (_: Exception) {
        }
    }
}
