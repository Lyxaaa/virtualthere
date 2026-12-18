package dev.virtualthere.server

import java.net.Inet4Address
import java.net.NetworkInterface

object Net {
    /** IPv4 addresses of the up, non-loopback interfaces; wired (eth*) first. */
    fun ipv4Addresses(): List<String> {
        val out = ArrayList<Pair<Int, String>>()
        try {
            for (ni in NetworkInterface.getNetworkInterfaces()?.toList().orEmpty()) {
                if (!ni.isUp || ni.isLoopback) continue
                for (a in ni.inetAddresses.toList()) {
                    if (a is Inet4Address && !a.isLoopbackAddress) {
                        val rank = if (ni.name.startsWith("eth")) 0 else 1
                        out.add(rank to (a.hostAddress ?: continue))
                    }
                }
            }
        } catch (_: Exception) {
        }
        return out.sortedBy { it.first }.map { it.second }
    }
}
