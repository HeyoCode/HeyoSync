package com.heyosync.tv

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.os.Build
import android.util.Log
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.Inet4Address
import java.net.InetAddress
import java.net.NetworkInterface
import java.util.concurrent.atomic.AtomicBoolean

/**
 * 局域网服务发布器：
 * 1) 通过 Android 原生 NsdManager 发布 `_heyosync._tcp.`（携带品牌、设备名、版本号）供电脑端秒发现；
 * 2) 每 3 秒向局域网 UDP 19839 发送轻量存活宣告，兼容屏蔽 mDNS 的老旧路由器。
 */
class DiscoveryBroadcaster(
    private val context: Context,
    private val controlPort: Int = StreamServer.CONTROL_PORT
) {
    private val nsdManager = context.getSystemService(Context.NSD_SERVICE) as? NsdManager
    private var regListener: NsdManager.RegistrationListener? = null
    private val running = AtomicBoolean(false)
    private var udpThread: Thread? = null

    val deviceDisplayName: String
        get() {
            val brand = Build.BRAND.orEmpty().trim()
            val model = Build.MODEL.orEmpty().trim()
            return if (model.startsWith(brand, ignoreCase = true) || brand.isEmpty()) {
                model.ifEmpty { "HeyoSync TV" }
            } else {
                "$brand $model"
            }
        }

    val brandKey: String
        get() = "${Build.MANUFACTURER} ${Build.BRAND}".trim().lowercase()

    val appVersionName: String
        get() = runCatching {
            context.packageManager.getPackageInfo(context.packageName, 0).versionName ?: "0.1.9"
        }.getOrDefault("0.1.9")

    val appVersionCode: Int
        get() = runCatching {
            val info = context.packageManager.getPackageInfo(context.packageName, 0)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                info.longVersionCode.toInt()
            } else {
                @Suppress("DEPRECATION")
                info.versionCode
            }
        }.getOrDefault(10)

    fun start() {
        if (!running.compareAndSet(false, true)) return
        registerNsd()
        startUdpBeacon()
    }

    fun stop() {
        if (!running.compareAndSet(true, false)) return
        regListener?.let { listener ->
            runCatching { nsdManager?.unregisterService(listener) }
        }
        regListener = null
        udpThread?.interrupt()
        udpThread = null
    }

    private fun registerNsd() {
        val mgr = nsdManager ?: return
        val info = NsdServiceInfo().apply {
            serviceName = "HeyoSync-${deviceDisplayName.take(28)}"
            serviceType = "_heyosync._tcp."
            port = controlPort
            setAttribute("name", deviceDisplayName)
            setAttribute("brand", brandKey)
            setAttribute("ver", appVersionName)
            setAttribute("code", appVersionCode.toString())
        }
        val listener = object : NsdManager.RegistrationListener {
            override fun onServiceRegistered(serviceInfo: NsdServiceInfo) {
                Log.i(TAG, "mDNS 注册成功: ${serviceInfo.serviceName}")
            }

            override fun onRegistrationFailed(serviceInfo: NsdServiceInfo, errorCode: Int) {
                Log.w(TAG, "mDNS 注册失败 code=$errorCode")
            }

            override fun onServiceUnregistered(serviceInfo: NsdServiceInfo) {}
            override fun onUnregistrationFailed(serviceInfo: NsdServiceInfo, errorCode: Int) {}
        }
        regListener = listener
        runCatching {
            mgr.registerService(info, NsdManager.PROTOCOL_DNS_SD, listener)
        }.onFailure {
            Log.w(TAG, "调用 NsdManager.registerService 异常: ${it.message}")
        }
    }

    private fun startUdpBeacon() {
        val ver = escapeJson(appVersionName)
        val code = appVersionCode
        udpThread = Thread({
            val payload = """{"app":"heyosync-tv","ver":"$ver","code":$code,"name":"${escapeJson(deviceDisplayName)}","brand":"${escapeJson(brandKey)}","port":$controlPort}"""
                .toByteArray(Charsets.UTF_8)
            runCatching {
                DatagramSocket().use { sock ->
                    sock.broadcast = true
                    val bcast = InetAddress.getByName("255.255.255.255")
                    while (running.get()) {
                        runCatching {
                            sock.send(DatagramPacket(payload, payload.size, bcast, UDP_BEACON_PORT))
                        }
                        try {
                            Thread.sleep(3000)
                        } catch (_: InterruptedException) {
                            break
                        }
                    }
                }
            }
        }, "heyosync-udp-beacon").apply {
            isDaemon = true
            start()
        }
    }

    private fun escapeJson(s: String): String =
        s.replace("\\", "\\\\").replace("\"", "\\\"")

    companion object {
        private const val TAG = "HeyoSyncDiscovery"
        const val UDP_BEACON_PORT = 19839

        /** 优选有线以太网或 Wi-Fi 真实局域网 IPv4 地址用于待机页展示（未联网时返回 null 由 TvI18n 渲染双语文案） */
        fun findBestLocalIpv4(): String? {
            var fallback: String? = null
            runCatching {
                val ifaces = NetworkInterface.getNetworkInterfaces() ?: return null
                while (ifaces.hasMoreElements()) {
                    val nif = ifaces.nextElement()
                    if (!nif.isUp || nif.isLoopback || nif.isVirtual) continue
                    val addrs = nif.inetAddresses
                    while (addrs.hasMoreElements()) {
                        val addr = addrs.nextElement()
                        if (addr is Inet4Address && !addr.isLoopbackAddress && !addr.isLinkLocalAddress) {
                            val ip = addr.hostAddress ?: continue
                            val name = nif.name.lowercase()
                            if (name.startsWith("eth") || name.startsWith("en")) {
                                return ip
                            }
                            if (fallback == null) fallback = ip
                        }
                    }
                }
            }
            return fallback
        }
    }
}
