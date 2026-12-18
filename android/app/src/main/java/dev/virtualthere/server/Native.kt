package dev.virtualthere.server

/**
 * JNI bridge to libvirtualthere.so (crates/vt-android).
 *
 * Functions that return a String report failure as `"error: <message>"`.
 */
object Native {
    init {
        System.loadLibrary("virtualthere")
    }

    /** Start (or restart) the USB/IP server. `""` = ok. Idempotent for the same arguments. */
    @JvmStatic external fun start(port: Int, allowCsv: String): String

    @JvmStatic external fun stop()

    /**
     * Export the device behind a UsbDeviceConnection file descriptor. The native side dup()s the
     * descriptor, so the caller keeps the connection open. Returns the busid (stable per
     * VID/PID/serial) or `"error: ..."`.
     */
    @JvmStatic external fun addDevice(fd: Int, label: String): String

    @JvmStatic external fun removeDevice(busid: String): Boolean

    /** JSON: running, port, listen[], exports[], attached[], logs[], last_error, run_error. */
    @JvmStatic external fun statusJson(): String

    /** JSON report of every ioctl the server needs. Do not run it on a device that is shared. */
    @JvmStatic external fun diagnose(fd: Int): String

    /** Like [diagnose], optionally also running SETINTERFACE to alternate setting 0. */
    @JvmStatic external fun diagnoseWith(fd: Int, setAlt0: Boolean): String
}
