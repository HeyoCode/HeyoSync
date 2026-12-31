package com.heyosync.tv

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

/**
 * 可选开机自动进入待机页接收器（默认关闭，遵守零后台常驻、不强占电视系统原则）
 */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != Intent.ACTION_BOOT_COMPLETED) return
        val store = TrustStore(context)
        if (!store.autoStartOnBoot) return

        val launch = Intent(context, MainActivity::class.java).apply {
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
        }
        runCatching { context.startActivity(launch) }
    }
}
