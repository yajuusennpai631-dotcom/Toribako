package dev.toribako.provisional

import android.app.Application
import android.content.Context
import android.os.Build
import java.io.File
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/**
 * 起動直後の停止など、画面で知らせられない失敗をファイルへ残す。
 *
 * 保存先はアプリ専用の外部フォルダ（Android/data/<package>/files）で、
 * 権限なしにファイルアプリから見える。URL、Cookie、認証情報は書かない。
 * 例外文にURLらしい文字列が混ざっていた場合は伏せる。
 */
object CrashLog {
    private const val FILE_NAME = "toribako-crash.log"
    private const val MAX_BYTES = 256 * 1024

    fun logFile(context: Context): File {
        val dir = context.getExternalFilesDir(null) ?: context.filesDir
        return File(dir, FILE_NAME)
    }

    fun write(context: Context, where: String, error: Throwable) {
        try {
            val file = logFile(context)
            if (file.exists() && file.length() > MAX_BYTES) file.delete()
            val time = SimpleDateFormat("yyyy-MM-dd HH:mm:ss", Locale.US).format(Date())
            val text = buildString {
                appendLine("[$time] $where")
                appendLine("device: ${Build.MANUFACTURER} ${Build.MODEL} / Android ${Build.VERSION.RELEASE} (API ${Build.VERSION.SDK_INT})")
                appendLine("error: ${error.javaClass.name}: ${sanitize(error.message)}")
                error.stackTrace.take(30).forEach { frame ->
                    appendLine("  at $frame")
                }
                var cause = error.cause
                var depth = 0
                while (cause != null && depth < 6) {
                    appendLine("cause[$depth]: ${cause.javaClass.name}: ${sanitize(cause.message)}")
                    cause.stackTrace.take(15).forEach { frame ->
                        appendLine("  at $frame")
                    }
                    cause = cause.cause
                    depth++
                }
                appendLine()
            }
            file.appendText(text)
        } catch (_: Throwable) {
            // ログ保存の失敗で本体を落とさない。
        }
    }

    /**
     * 例外と根本原因を1行にまとめる。スクリーンショット1枚で
     * 原因が分かるよう、種類と文を根本までつなぐ。URLは伏せる。
     */
    fun summarize(error: Throwable): String {
        val parts = mutableListOf<String>()
        var current: Throwable? = error
        var depth = 0
        while (current != null && depth < 6) {
            val message = sanitize(current.message)
            parts += if (message == "(no message)") {
                current.javaClass.simpleName
            } else {
                "${current.javaClass.simpleName}: $message"
            }
            current = current.cause
            depth++
        }
        return parts.joinToString(" <- ").take(400)
    }

    private fun sanitize(message: String?): String {
        if (message.isNullOrBlank()) return "(no message)"
        return message
            .replace(Regex("""https?://[^\s]+"""), "[url]")
            .filter { !it.isISOControl() || it == '\n' || it == '\t' }
            .take(500)
    }
}

/** 未捕捉例外をログへ残してから、通常の停止処理へ渡す。 */
class ToribakoApp : Application() {
    override fun onCreate() {
        super.onCreate()
        // Sealと同じく、Application起動直後から裏でエンジンを初期化する。
        ToribakoEngine.init(this)
        val previous = Thread.getDefaultUncaughtExceptionHandler()
        Thread.setDefaultUncaughtExceptionHandler { thread, error ->
            CrashLog.write(this, "uncaught on ${thread.name}", error)
            if (previous != null) {
                previous.uncaughtException(thread, error)
            } else {
                android.os.Process.killProcess(android.os.Process.myPid())
            }
        }
    }
}
