package com.screengo

import android.app.Activity
import android.graphics.BitmapFactory
import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Bundle
import android.util.Log
import android.view.MotionEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.widget.Button
import android.widget.EditText
import android.widget.ImageView
import android.content.SharedPreferences
import android.os.Handler
import android.os.Looper
import android.widget.TextView
import android.widget.Toast
import java.util.concurrent.atomic.AtomicBoolean

class MainActivity : Activity(), SurfaceHolder.Callback {

    private lateinit var surfaceView: SurfaceView
    private lateinit var imageView: ImageView
    private lateinit var hostEdit: EditText
    private lateinit var connectBtn: Button
    private lateinit var statsText: TextView
    private lateinit var lowBtn: Button
    private lateinit var medBtn: Button
    private lateinit var highBtn: Button
    private lateinit var prefs: SharedPreferences
    private val handler = Handler(Looper.getMainLooper())

    private var codec: MediaCodec? = null
    private var surfaceReady = AtomicBoolean(false)
    private var running = AtomicBoolean(false)
    private var handle: Long = 0
    private var lastMoveTs = System.currentTimeMillis()
    private var lastScrollX = 0f
    private var lastScrollY = 0f
    private var lastFingerCount = 0
    private var lastScrollTs = 0L
    private var lastInputTs = 0L

    private val TAG = "screen_go"
    private var drainThread: Thread? = null
    private val drainStop = AtomicBoolean(false)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_main)
        surfaceView = findViewById(R.id.surfaceView)
        imageView = findViewById(R.id.imageView)
        hostEdit = findViewById(R.id.hostEdit)
        connectBtn = findViewById(R.id.connectBtn)
        statsText = findViewById(R.id.statsText)
        surfaceView.holder.addCallback(this)
        connectBtn.setOnClickListener { toggleConnect() }
        lowBtn = findViewById(R.id.lowBtn)
        medBtn = findViewById(R.id.medBtn)
        highBtn = findViewById(R.id.highBtn)
        lowBtn.setOnClickListener { setQuality(50) }
        medBtn.setOnClickListener { setQuality(75) }
        highBtn.setOnClickListener { setQuality(90) }
        prefs = getSharedPreferences("screen_go", MODE_PRIVATE)
        // Load saved address
        val saved = prefs.getString("host", "127.0.0.1:7777")
        if (saved != null) hostEdit.setText(saved)
        // Auto-connect after 1 second
        handler.postDelayed({ autoConnect() }, 1000)
    }

    private fun autoConnect() {
        if (running.get()) return
        val hostPort = hostEdit.text.toString().trim()
        val parts = hostPort.split(":")
        val host = if (parts.size >= 1) parts[0] else "127.0.0.1"
        val port = if (parts.size >= 2) parts[1].toIntOrNull() ?: 7777 else 7777
        prefs.edit().putString("host", hostPort).apply()
        running.set(true)
        connectBtn.text = "Disconnect"
        Thread { runSession(host, port) }.start()
    }

    private fun setQuality(q: Int) {
        if (handle != 0L) {
            NativeBridge.nativeSendControl(handle, 4, q)
            updateStats("quality set to $q")
        }
    }

    private fun toggleConnect() {
        if (running.get()) {
            running.set(false)
            if (handle != 0L) NativeBridge.nativeClose(handle)
            handle = 0
            connectBtn.text = "Connect"
            updateStats("disconnected")
            return
        }
        val hostPort = hostEdit.text.toString().trim()
        val parts = hostPort.split(":")
        val host = if (parts.size >= 1) parts[0] else "127.0.0.1"
        val port = if (parts.size >= 2) parts[1].toIntOrNull() ?: 7777 else 7777
        prefs.edit().putString("host", hostPort).apply()
        running.set(true)
        connectBtn.text = "Disconnect"
        Thread { runSession(host, port) }.start()
    }

    private fun runSession(host: String, port: Int) {
        handle = NativeBridge.nativeConnect(host, port)
        if (handle == 0L) {
            runOnUiThread { updateStats("connect failed") }
            running.set(false)
            runOnUiThread { connectBtn.text = "Connect" }
            return
        }
        runOnUiThread { updateStats("connected") }
        // Send control: set mode mirror (0)
        NativeBridge.nativeSendControl(handle, 1, 0)

        val frameCount = intArrayOf(0)
        val byteCount = longArrayOf(0)
        val lastStat = longArrayOf(System.currentTimeMillis())

        while (running.get()) {
            val frame = NativeBridge.nativeReadFrame(handle)
            if (frame == null) {
                runOnUiThread { updateStats("stream closed") }
                break
            }
            if (frame.size < 1) continue
            val tag = frame[0].toInt() and 0xFF
            when (tag) {
                0x10 -> { // H.264
                    if (frame.size < 2) continue
                    val isKey = (frame[1].toInt() and 0xFF) == 1
                    val payload = frame.copyOfRange(2, frame.size)
                    byteCount[0] = byteCount[0] + payload.size
                    frameCount[0]++
                    feedH264(payload, isKey)
                }
                0x01 -> { // JPEG
                    val payload = frame.copyOfRange(1, frame.size)
                    byteCount[0] = byteCount[0] + payload.size
                    frameCount[0]++
                    showJpeg(payload)
                }
                0x02 -> { // ping
                    if (frame.size >= 9) {
                        val now = System.currentTimeMillis()
                        NativeBridge.nativeSendPing(handle, (now and 0xFFFFFFFF).toInt(), (now shr 32).toInt())
                    }
                }
            }
            val now = System.currentTimeMillis()
            if (now - lastStat[0] >= 500) {
                val dt = (now - lastStat[0]) / 1000.0
                val fps = if (dt > 0) frameCount[0] / dt else 0.0
                val mbps = if (dt > 0) (byteCount[0] * 8.0) / (dt * 1_000_000.0) else 0.0
                runOnUiThread { updateStats(String.format("%.0f fps | %.1f Mbps", fps, mbps)) }
                frameCount[0] = 0
                byteCount[0] = 0
                lastStat[0] = now
            }
        }
        if (handle != 0L) {
            NativeBridge.nativeClose(handle)
            handle = 0
        }
        running.set(false)
        runOnUiThread { connectBtn.text = "Connect" }
        releaseCodec()
    }

    private fun feedH264(data: ByteArray, isKey: Boolean) {
        val c = codec ?: initCodec() ?: return
        try {
            val idx = c.dequeueInputBuffer(10000)
            if (idx >= 0) {
                val buf = c.getInputBuffer(idx)!!
                buf.clear()
                buf.put(data)
                c.queueInputBuffer(idx, 0, data.size, System.nanoTime() / 1000, 0)
            }

        } catch (e: Exception) {
            Log.e(TAG, "feedH264 error: ${e.message}")
        }

    }

    private fun initCodec(): MediaCodec? {
        if (!surfaceReady.get()) return null
        return try {
            val c = MediaCodec.createDecoderByType("video/avc")
            val format = MediaFormat.createVideoFormat("video/avc", 1280, 800)
            format.setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, 4 * 1024 * 1024)
            format.setInteger(MediaFormat.KEY_FRAME_RATE, 60)
            try { format.setInteger(MediaFormat.KEY_LOW_LATENCY, 1) } catch (_: Exception) {}
            c.configure(format, surfaceView.holder.surface, null, 0)
            c.start()
            codec = c
            startDrain(c)
            runOnUiThread {
                surfaceView.visibility = View.VISIBLE
                imageView.visibility = View.GONE
            }
            c
        } catch (e: Exception) {
            Log.e(TAG, "initCodec error: ${e.message}")
            null
        }
    }

    private fun startDrain(c: MediaCodec) {
        drainStop.set(false)
        val info = MediaCodec.BufferInfo()
        drainThread = Thread {
            while (!drainStop.get()) {
                try {
                    val outIdx = c.dequeueOutputBuffer(info, 10000)
                    if (outIdx >= 0) {
                        c.releaseOutputBuffer(outIdx, true)
                    }
                } catch (_: Exception) {
                    break
                }
            }
        }.apply { start() }
    }

    private fun releaseCodec() {
        drainStop.set(true)
        try { drainThread?.join(500) } catch (_: Exception) {}
        drainThread = null
        try { codec?.stop() } catch (_: Exception) {}
        try { codec?.release() } catch (_: Exception) {}
        codec = null
    }

    private fun showJpeg(data: ByteArray) {
        val bmp = BitmapFactory.decodeByteArray(data, 0, data.size) ?: return
        runOnUiThread {
            imageView.setImageBitmap(bmp)
            imageView.visibility = View.VISIBLE
            surfaceView.visibility = View.GONE
        }
    }

    private fun updateStats(s: String) {
        statsText.text = s
    }

    // SurfaceHolder.Callback
    override fun surfaceCreated(holder: SurfaceHolder) {
        surfaceReady.set(true)
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, w: Int, h: Int) {}

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        surfaceReady.set(false)
        releaseCodec()
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        if (!running.get() || handle == 0L) return super.onTouchEvent(event)

        val pointerCount = event.getPointerCount()
        val ids = mutableListOf<Int>()
        val xs = mutableListOf<Float>()
        val ys = mutableListOf<Float>()
        for (i in 0 until pointerCount) {
            ids.add(event.getPointerId(i))
            xs.add(event.getX(i))
            ys.add(event.getY(i))
        }

        // Primary pointer (first one) controls cursor movement
        val primaryId = ids[0]
        val primaryX = xs[0]
        val primaryY = ys[0]
        val w = surfaceView.width.toFloat().coerceAtLeast(1f)
        val h = surfaceView.height.toFloat().coerceAtLeast(1f)
        val nx = (primaryX / w).coerceIn(0f, 1f)
        val ny = (primaryY / h).coerceIn(0f, 1f)
        val x = (nx * 65535).toInt()
        val y = (ny * 65535).toInt()

        val action = when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> 0
            MotionEvent.ACTION_MOVE -> 1
            MotionEvent.ACTION_UP -> 2
            MotionEvent.ACTION_CANCEL -> 3
            else -> 1
        }
        val tool = if (event.getToolType(0) == MotionEvent.TOOL_TYPE_STYLUS) 1 else 0
        val now = System.currentTimeMillis()
        val dt = ((now - lastMoveTs) * 1000).toInt().coerceIn(0, 65535)
        lastMoveTs = now
        val pressure = (event.getPressure(0) * 65535).toInt().coerceIn(0, 65535)

        // Only send cursor movement for single finger
        if (pointerCount < 2) {
            val now = System.currentTimeMillis()
            val dtInput = now - lastInputTs
            if (dtInput > 16) {
                Thread {
                    NativeBridge.nativeSendInput(handle, primaryId, action, tool, 1, x, y, pressure, dt)
                }.start()
                lastInputTs = now
            }
        }

        // Multi-touch: two-finger scroll
        if (pointerCount >= 2) {
            val centerX = (xs[0] + xs[1]) / 2f
            val centerY = (ys[0] + ys[1]) / 2f
            if (lastFingerCount >= 2) {
                val dx = (centerX - lastScrollX).toInt()
                val dy = (centerY - lastScrollY).toInt()
                // Only send scroll if moved significantly (prevent flooding)
                if (dx * dx + dy * dy > 1) {
                    val now = System.currentTimeMillis()
                    val dt = now - lastScrollTs
                    if (dt > 16) {  // max 60 fps
                        Thread {
                            NativeBridge.nativeSendScroll(handle, dx, dy)
                        }.start()
                        lastScrollTs = now
                    }
                }
            }
            lastScrollX = centerX
            lastScrollY = centerY
            lastFingerCount = pointerCount
        } else {
            lastFingerCount = pointerCount
        }

        if (action == 0) surfaceView.requestPointerCapture()
        return true
    }

    override fun onDestroy() {
        running.set(false)
        if (handle != 0L) NativeBridge.nativeClose(handle)
        releaseCodec()
        super.onDestroy()
    }
}
