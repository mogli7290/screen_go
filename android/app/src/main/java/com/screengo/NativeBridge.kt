package com.screengo

object NativeBridge {
    init {
        System.loadLibrary("screen_android")
    }

    external fun nativeConnect(host: String, port: Int): Long
    external fun nativeReadFrame(handle: Long): ByteArray?
    external fun nativeSendInput(
        handle: Long,
        pointerId: Int,
        action: Int,
        tool: Int,
        flags: Int,
        x: Int,
        y: Int,
        pressure: Int,
        dtUs: Int
    ): Int
    external fun nativeSendScroll(handle: Long, dx: Int, dy: Int): Int
    external fun nativeSendControl(handle: Long, cmd: Int, arg: Int): Int
    external fun nativeSendPing(handle: Long, tsLow: Int, tsHigh: Int): Int
    external fun nativeClose(handle: Long)
}
