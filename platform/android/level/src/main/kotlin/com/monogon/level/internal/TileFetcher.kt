package com.monogon.level.internal

import okhttp3.Call
import okhttp3.Callback
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response
import java.io.IOException
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.TimeUnit

/**
 * Fetches tiles for the engine with OkHttp (HTTP/2 and the system's proxy, VPN and certificate setup).
 *
 * The engine decides what to fetch and when; this only moves bytes. It asks for gzip explicitly, which stops OkHttp
 * from transparently inflating, so tiles reach the engine (and its disk cache) still compressed.
 */
internal class TileFetcher(private val client: OkHttpClient = defaultClient()) {
    /** Set once the engine exists. The engine only fetches after it has been created, so this is always set in time. */
    @Volatile var engine: Long = 0

    private val calls = ConcurrentHashMap<Long, Call>()

    /** Called by the engine, from a native thread. */
    @Suppress("unused")
    fun fetch(id: Long, url: String, priority: Int) {
        val request = Request.Builder().url(url).header("Accept-Encoding", "gzip").build()
        val call = client.newCall(request)
        calls[id] = call
        call.enqueue(object : Callback {
            override fun onFailure(call: Call, e: IOException) {
                calls.remove(id)
                if (call.isCanceled()) {
                    Native.fetchComplete(engine, id, STATUS_CANCELLED, null)
                } else {
                    val message = e.message ?: e.javaClass.simpleName
                    Native.fetchComplete(engine, id, STATUS_FAILED, message.encodeToByteArray())
                }
            }

            override fun onResponse(call: Call, response: Response) {
                calls.remove(id)
                response.use {
                    val body = try {
                        it.body.bytes()
                    } catch (e: IOException) {
                        val message = e.message ?: "read failed"
                        Native.fetchComplete(engine, id, STATUS_FAILED, message.encodeToByteArray())
                        return
                    }
                    Native.fetchComplete(engine, id, it.code, body)
                }
            }
        })
    }

    /** Called by the engine, from a native thread, when a tile is no longer wanted. */
    @Suppress("unused")
    fun cancel(id: Long) {
        calls.remove(id)?.cancel()
    }

    private companion object {
        const val STATUS_FAILED = -1
        const val STATUS_CANCELLED = -2

        fun defaultClient(): OkHttpClient = OkHttpClient.Builder()
            .connectTimeout(10, TimeUnit.SECONDS)
            .readTimeout(20, TimeUnit.SECONDS)
            .build()
    }
}
