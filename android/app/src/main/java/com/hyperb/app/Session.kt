package com.hyperb.app

import org.json.JSONArray
import org.json.JSONObject

/**
 * One session with a hypereffect server, run by the Rust core.
 *
 * [run] blocks a background thread until the session is over and then frees
 * the native handle; every other call takes [lock] and does nothing after that.
 */
class Session(address: String, link: Boolean, reload: Boolean) {
    private var handle = RustBridge.open(address, link, reload)
    private val lock = Any()

    fun snapshot(): Snapshot? = synchronized(lock) {
        if (handle == 0L) null else Snapshot.parse(RustBridge.snapshot(handle))
    }

    /** Returns the URLs a button asked to open. */
    fun input(id: String, value: String?, event: String?): List<Open> = synchronized(lock) {
        if (handle == 0L) return emptyList()
        val a = JSONArray(RustBridge.input(handle, id, value, event))
        List(a.length()) { a.getJSONObject(it).let { o -> Open(o.getString("url"), o.getBoolean("app")) } }
    }

    fun pickFiles(id: String, files: List<PickedFile>) = synchronized(lock) {
        if (handle == 0L) return
        val meta = JSONArray()
        files.forEach { meta.put(JSONObject().put("name", it.name).put("type", it.type).put("size", it.data.size)) }
        val data = ByteArray(files.sumOf { it.data.size })
        var at = 0
        for (f in files) {
            f.data.copyInto(data, at)
            at += f.data.size
        }
        RustBridge.pickFiles(handle, id, meta.toString(), data)
    }

    fun cancel() = synchronized(lock) {
        if (handle != 0L) RustBridge.cancel(handle)
    }

    fun run(onUpdate: (Snapshot) -> Unit) {
        val h = synchronized(lock) { handle }
        if (h == 0L) return
        while (RustBridge.await(h)) {
            snapshot()?.let(onUpdate)
        }
        synchronized(lock) {
            RustBridge.free(h)
            handle = 0L
        }
    }
}

/** A file the user picked in a file control; [type] is its media type, or "" if unknown. */
class PickedFile(val name: String, val type: String, val data: ByteArray)

/** A URL a button asked to open: a hyperb address if [app], else a web page or an email address. */
class Open(val url: String, val app: Boolean)

class Snapshot(
    val url: String,
    /** The user-facing `hyperb://` form of [url], for the address bar. */
    val address: String,
    val label: String,
    /** The name the app gives itself, or else [label]. */
    val title: String,
    /** The app's icon, if it sent one; `data:` and `https` URLs are shown ([loadIcon]). */
    val icon: String?,
    /** What the app says it is, if it said so. */
    val description: String?,
    /** `connecting`, `open` or `closed`. */
    val state: String,
    val reason: String?,
    /** Controls are enabled only while connected. */
    val connected: Boolean,
    val tree: List<Node>,
    /** Log messages the app sent since the last snapshot. */
    val logs: List<LogMessage>,
) {
    companion object {
        fun parse(json: String): Snapshot {
            val o = JSONObject(json)
            return Snapshot(
                url = o.getString("url"),
                address = o.optString("address", o.getString("url")),
                label = o.getString("label"),
                title = o.optString("title", o.getString("label")),
                icon = o.opt("icon") as? String,
                description = (o.opt("description") as? String)?.trim()?.takeIf { it.isNotEmpty() },
                state = o.getString("state"),
                reason = o.opt("reason") as? String,
                connected = o.optBoolean("connected"),
                tree = Node.list(o.optJSONArray("tree")),
                logs = o.optJSONArray("logs")?.let { a ->
                    List(a.length()) {
                        val l = a.getJSONObject(it)
                        LogMessage(
                            summary = l.getString("summary"),
                            detail = (l.opt("detail") as? String)?.takeIf { it.isNotEmpty() },
                            type = l.optString("type", "info"),
                        )
                    }
                } ?: emptyList(),
            )
        }
    }
}

/** A log message from the app: something to tell the user. */
class LogMessage(val summary: String, val detail: String?, val type: String)

/** The history (most recent first) and favorites, from [RustBridge.library]. */
class Library(val history: List<Entry>, val favorites: List<Entry>) {
    class Entry(val address: String, val title: String, val icon: String?)

    fun isFavorite(address: String?) = favorites.any { it.address == address }

    /** A demo app, offered while the history is empty; demo apps never go to the history. */
    class Demo(val address: String, val title: String, val about: String)

    companion object {
        val EMPTY = Library(emptyList(), emptyList())

        val demos: List<Demo> by lazy {
            val a = org.json.JSONArray(RustBridge.demos())
            List(a.length()) {
                val d = a.getJSONObject(it)
                Demo(d.getString("address"), d.getString("title"), d.getString("about"))
            }
        }

        fun parse(json: String): Library {
            val o = JSONObject(json)
            fun list(key: String): List<Entry> {
                val a = o.optJSONArray(key) ?: return emptyList()
                return List(a.length()) {
                    val e = a.getJSONObject(it)
                    Entry(e.getString("address"), e.optString("title", e.getString("address")), e.opt("icon") as? String)
                }
            }
            return Library(list("history"), list("favorites"))
        }
    }
}

/** A resolved element: attributes are already evaluated, and `$value` holds the bound signal. */
class Node(val id: String, val type: String, val attrs: JSONObject, val children: List<Node>) {
    fun str(k: String): String? = attrs.opt(k) as? String
    fun bool(k: String): Boolean = attrs.opt(k) == true
    fun num(k: String): Double? = (attrs.opt(k) as? Number)?.toDouble()
    fun has(k: String): Boolean = attrs.has(k) && !attrs.isNull(k)
    val visible get() = bool("visible")
    val bound: Any? get() = attrs.opt("\$value").takeUnless { it == JSONObject.NULL }

    companion object {
        fun list(a: JSONArray?): List<Node> =
            if (a == null) emptyList() else List(a.length()) { parse(a.getJSONObject(it)) }

        private fun parse(o: JSONObject) = Node(
            id = o.getString("id"),
            type = o.getString("type"),
            attrs = o.optJSONObject("attrs") ?: JSONObject(),
            children = list(o.optJSONArray("children")),
        )
    }
}

/** JSON for a value written to a bound signal. */
object Json {
    fun str(s: String): String = JSONObject.quote(s)
    fun bool(b: Boolean): String = b.toString()
    fun num(v: Double?): String = when {
        v == null || !v.isFinite() -> "null"
        v == Math.rint(v) && Math.abs(v) < 9e15 -> v.toLong().toString()
        else -> v.toString()
    }
}
