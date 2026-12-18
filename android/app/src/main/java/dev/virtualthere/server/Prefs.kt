package dev.virtualthere.server

import android.content.Context
import android.content.SharedPreferences

/** Small typed wrapper around SharedPreferences. */
class Prefs(context: Context) {
    private val sp: SharedPreferences =
        context.applicationContext.getSharedPreferences("virtualthere", Context.MODE_PRIVATE)

    var port: Int
        get() = sp.getInt("port", DEFAULT_PORT)
        set(v) = sp.edit().putInt("port", v).apply()

    /** Comma separated CIDR list; empty allows everyone on the LAN. */
    var allow: String
        get() = sp.getString("allow", "") ?: ""
        set(v) = sp.edit().putString("allow", v.trim()).apply()

    var startOnBoot: Boolean
        get() = sp.getBoolean("start_on_boot", false)
        set(v) = sp.edit().putBoolean("start_on_boot", v).apply()

    /** Whether the user wants the server running (the service is started when the app opens). */
    var serverWanted: Boolean
        get() = sp.getBoolean("server_wanted", true)
        set(v) = sp.edit().putBoolean("server_wanted", v).apply()

    fun isAuto(key: String): Boolean = sp.getStringSet("auto", emptySet())?.contains(key) == true

    fun setAuto(key: String, on: Boolean) {
        val set = HashSet(sp.getStringSet("auto", emptySet()) ?: emptySet())
        if (on) set.add(key) else set.remove(key)
        sp.edit().putStringSet("auto", set).apply()
    }

    companion object {
        const val DEFAULT_PORT = 3240
    }
}
