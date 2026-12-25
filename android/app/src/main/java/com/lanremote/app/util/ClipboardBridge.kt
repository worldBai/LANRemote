package com.lanremote.app.util

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.os.Handler
import android.os.Looper

/**
 * Monitors and updates the Android system clipboard for bidirectional text sync.
 */
class ClipboardBridge(
    context: Context,
    private val onLocalChange: () -> Unit,
) {
    private val appContext = context.applicationContext
    private val manager = appContext.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
    private val mainHandler = Handler(Looper.getMainLooper())

    @Volatile
    private var lastWrittenText: String? = null

    init {
        manager.addPrimaryClipChangedListener {
            val current = readText()
            if (current != null && current == lastWrittenText) {
                return@addPrimaryClipChangedListener
            }
            onLocalChange()
        }
    }

    fun readText(): String? {
        return try {
            val clip = manager.primaryClip ?: return null
            if (clip.itemCount == 0) return null
            clip.getItemAt(0).coerceToText(appContext)?.toString()
        } catch (_: Exception) {
            null
        }
    }

    fun writeText(text: String) {
        lastWrittenText = text
        mainHandler.post {
            try {
                manager.setPrimaryClip(ClipData.newPlainText("LANRemote", text))
            } catch (_: Exception) {
            }
        }
    }
}
