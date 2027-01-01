package com.sshr.android.ui

import com.sshr.core.ExternalInfo
import com.sshr.core.HistoryItem
import com.sshr.core.SessionKind

fun kindName(kind: SessionKind): String = if (kind == SessionKind.CLAUDE) "Claude" else "终端"

/** Where a session elsewhere runs and what it is doing. */
fun externalDetail(info: ExternalInfo, home: String): String =
    listOfNotNull(info.source, info.status, shorten(info.session.cwd, home)).joinToString(" · ")

/** When a past session was last used, and whether it runs on sshr now. */
fun historyDetail(item: HistoryItem, now: Long, running: Boolean, home: String): String =
    listOfNotNull("运行中".takeIf { running }, age(now - item.updatedAt.toLong()), shorten(item.cwd, home)).joinToString(" · ")

/** `path` with the home directory as `~`. */
fun shorten(path: String, home: String): String {
    val rest = path.removePrefix(home)
    return if (home.isNotEmpty() && path.startsWith(home) && (rest.isEmpty() || rest.startsWith("/"))) "~$rest" else path
}

fun age(seconds: Long): String = when {
    seconds < 60 -> "刚刚"
    seconds < 3600 -> "${seconds / 60} 分钟前"
    seconds < 86_400 -> "${seconds / 3600} 小时前"
    else -> "${seconds / 86_400} 天前"
}

/** The directory above `path`; `null` for the root. */
fun parentDirectory(path: String): String? {
    val trimmed = path.trimEnd('/')
    if ('/' !in trimmed) return null
    return trimmed.substringBeforeLast('/').ifEmpty { "/" }
}

fun joinPath(directory: String, name: String): String = "${directory.trimEnd('/')}/$name"
