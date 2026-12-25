package dev.toribako.provisional

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.ClipboardManager
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.Uri as AndroidUri
import android.provider.Settings
import androidx.core.content.FileProvider
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.IBinder
import android.provider.MediaStore
import android.webkit.MimeTypeMap
import androidx.core.app.NotificationCompat
import com.yausername.aria2c.Aria2c
import com.yausername.ffmpeg.FFmpeg
import com.yausername.youtubedl_android.YoutubeDL
import com.yausername.youtubedl_android.YoutubeDLRequest
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.concurrent.thread

/**
 * ToribakoのAndroid用エンジン受け口。
 *
 * Rust側（seal-rust-engine）からJNIで呼ばれる。引数生成・進捗解析・
 * キュー・履歴はRustが担当し、ここはyoutubedl-androidの初期化・実行・
 * 停止、Downloadsへの公開、共有テキストの受け渡しだけを持つ。
 * 引数はJSON配列で受け取り、シェルは経由しない。
 * URLや認証情報をログへは出さない。
 */
object ToribakoEngine {
    private const val MAX_QUEUED_LINES = 2000
    private const val MAX_LINE_CHARS = 64 * 1024
    // 情報JSONは行キューを通さず全体で渡す。その上限（Rust側16MiBと合わせる）。
    private const val MAX_INFO_CHARS = 16 * 1024 * 1024

    @Volatile
    private var appContext: Context? = null
    private val initLatch = CountDownLatch(1)
    private val initStarted = AtomicBoolean(false)

    @Volatile
    private var initError: String? = null

    private class Job {
        val lines = ArrayDeque<String>()
        @Volatile var done = false
        @Volatile var exitCode = -1
        @Volatile var error: String? = null
        // initializing（エンジン展開待ち）/ running / done。
        // Rust側は初期化待ちを情報取得タイムアウトへ含めない。
        @Volatile var stage = "initializing"
        @Volatile var cancelled = false
        // 情報取得JSON全体。巨大な1行を行キューで切り捨てないための別経路。
        @Volatile var infoOutput: String? = null
        @Volatile var infoTooLarge = false
    }

    private val jobs = ConcurrentHashMap<String, Job>()

    // すずめ便（Rust内直接取得）の通知キャンセル印。Rust側が進捗のたびに確認する。
    private val directCancelled = ConcurrentHashMap.newKeySet<String>()

    @Volatile
    private var sharedText: String? = null

    /** MainActivityから呼ぶ。エンジンの展開は時間がかかるため裏で行う。 */
    @JvmStatic
    fun init(context: Context) {
        appContext = context.applicationContext
        if (!initStarted.compareAndSet(false, true)) return
        thread(name = "toribako-engine-init") {
            var stage = "YoutubeDL"
            try {
                // Sealと同じくApplication起動直後から裏で初期化する。
                // 順番はYoutubeDL、FFmpeg、Aria2c。
                YoutubeDL.getInstance().init(context.applicationContext)
                stage = "FFmpeg"
                FFmpeg.getInstance().init(context.applicationContext)
                stage = "Aria2c"
                Aria2c.getInstance().init(context.applicationContext)
            } catch (e: Throwable) {
                // UnsatisfiedLinkError等のErrorでもアプリごと落とさず、理由を残す。
                // 画面の文だけで原因が分かるよう、段階と根本原因まで含める。
                CrashLog.write(context.applicationContext, "ToribakoEngine.init:$stage", e)
                initError = "エンジンの初期化に失敗しました（$stage: ${CrashLog.summarize(e)}）"
            } finally {
                initLatch.countDown()
            }
        }
    }

    /** 同梱yt-dlpの版。初期化前でも分かる範囲で返す。 */
    @JvmStatic
    fun version(): String {
        val context = appContext ?: return ""
        return try {
            YoutubeDL.getInstance().versionName(context) ?: ""
        } catch (e: Throwable) {
            ""
        }
    }

    /**
     * yt-dlpを実行開始する。成功なら空文字、失敗なら "ERROR:..." を返す。
     * 進捗と出力行は poll で受け取る。
     */
    @JvmStatic
    fun start(processId: String, argsJson: String): String {
        val context = appContext ?: return "ERROR:エンジンが初期化されていません"
        val args = try {
            val array = JSONArray(argsJson)
            List(array.length()) { array.optString(it) }
        } catch (e: Throwable) {
            return "ERROR:引数を読めませんでした"
        }
        if (args.isEmpty()) return "ERROR:引数が空です"
        val job = Job()
        jobs[processId] = job
        thread(name = "toribako-download") {
            try {
                if (!initLatch.await(180, TimeUnit.SECONDS)) {
                    throw IllegalStateException("初期化が終わりませんでした")
                }
                initError?.let { throw IllegalStateException(it) }
                // 初期化待ちの間にキャンセルされていたら実行へ進まない。
                if (job.cancelled) throw IllegalStateException("キャンセルしました")
                val request = YoutubeDLRequest(emptyList())
                request.addCommands(adjustArgsForAndroid(args))
                job.stage = "running"
                // 情報取得の標準出力は巨大な1行JSONで、完了後に全体を
                // infoOutputで渡す。コールバック行も行キューへ入れると
                // 切り捨てられたJSONと完全なJSONが二重に届いて解析が壊れるため、
                // 情報取得ではコールバック行をenqueueしない。
                val isInfoRequest =
                    args.any { it == "--dump-single-json" || it == "--dump-json" }
                DownloadService.start(context, processId)
                try {
                    val response = YoutubeDL.getInstance().execute(request, processId) { progress, _, line ->
                        if (!isInfoRequest && !line.isNullOrBlank()) {
                            enqueue(job, line)
                        }
                        if (progress >= 0f) {
                            DownloadService.updateProgress(context, processId, progress.toInt())
                        }
                    }
                    // 情報取得（--dump-single-json）の出力は標準出力全体が要る。
                    // 巨大な1行JSONを行キュー（1行64K切り捨て）へ入れると
                    // 壊れるため、完了後に全体を上限付きでそのまま渡す。
                    if (isInfoRequest) {
                        val out = response.out ?: ""
                        if (out.length > MAX_INFO_CHARS) {
                            job.infoTooLarge = true
                        } else {
                            job.infoOutput = out
                        }
                    }
                    response.err?.lineSequence()
                        ?.filter { it.contains("ERROR:") }
                        ?.forEach { enqueue(job, it) }
                    job.exitCode = response.exitCode
                } finally {
                    DownloadService.stop(context, processId)
                }
            } catch (e: YoutubeDL.CanceledException) {
                job.exitCode = 130
                job.cancelled = true
            } catch (e: Throwable) {
                job.exitCode = 1
                job.error = sanitize(e.message)
            } finally {
                job.stage = "done"
                job.done = true
            }
        }
        return ""
    }

    /** 蓄えた出力行と状態をJSONで返す。行は取り出すと消える。 */
    @JvmStatic
    fun poll(processId: String): String {
        val job = jobs[processId]
            ?: return JSONObject()
                .put("done", true)
                .put("exitCode", 1)
                .put("lines", JSONArray())
                .put("error", "対象のダウンロードが見つかりません")
                .toString()
        val lines = JSONArray()
        synchronized(job.lines) {
            while (job.lines.isNotEmpty()) {
                lines.put(job.lines.removeFirst())
            }
        }
        val result = JSONObject()
            .put("done", job.done)
            .put("exitCode", job.exitCode)
            .put("lines", lines)
            .put("stage", job.stage)
            .put("cancelled", job.cancelled)
            .put("infoTooLarge", job.infoTooLarge)
        if (job.done) {
            job.infoOutput?.let { result.put("infoOutput", it) }
        }
        job.error?.let { result.put("error", it) }
        if (job.done) jobs.remove(processId)
        return result.toString()
    }

    /** ダウンロードを止める。Rust側のキャンセルと通知のボタンから呼ばれる。 */
    @JvmStatic
    fun cancel(processId: String): String {
        // 通知ボタンからのキャンセルもRust側へ伝わるよう印を付ける。
        // これが無いと終了コードだけ見て「失敗」として履歴に残る。
        jobs[processId]?.cancelled = true
        directCancelled.add(processId)
        return try {
            YoutubeDL.getInstance().destroyProcessById(processId)
            ""
        } catch (e: Throwable) {
            ""
        }
    }

    /** すずめ便ダウンロード中の通知・フォアグラウンドサービスを始める。 */
    @JvmStatic
    fun startDirectNotification(key: String): String {
        val context = appContext ?: return ""
        directCancelled.remove(key)
        DownloadService.start(context, key)
        return ""
    }

    /** すずめ便の通知へ進捗を反映する（percentは-1で不明、pausedは"1"で一時停止中）。 */
    @JvmStatic
    fun updateDirectNotification(key: String, percent: String, paused: String): String {
        val context = appContext ?: return ""
        DownloadService.updateProgress(context, key, percent.toIntOrNull() ?: -1, paused == "1")
        return ""
    }

    /** すずめ便の通知・フォアグラウンドサービスを止める。 */
    @JvmStatic
    fun stopDirectNotification(key: String): String {
        val context = appContext ?: return ""
        DownloadService.stop(context, key)
        return ""
    }

    /** 通知のキャンセルボタンが押されたか（"1"なら押された）。 */
    @JvmStatic
    fun directNotificationCancelled(key: String): String =
        if (directCancelled.contains(key)) "1" else ""

    /**
     * 更新APKのインストール画面を開く。
     * 「不明なアプリのインストール」許可が無い場合は設定画面へ案内し、
     * その旨を "ERROR:..." で返す。署名が今のアプリと違うAPKは
     * Android側でインストールできない（画面側でも案内する）。
     */
    @JvmStatic
    fun installApk(path: String): String {
        val context = appContext ?: return "ERROR:エンジンが初期化されていません"
        val file = File(path)
        if (!file.isFile) return "ERROR:更新ファイルが見つかりません"
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
            !context.packageManager.canRequestPackageInstalls()
        ) {
            return try {
                val intent = Intent(
                    Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                    AndroidUri.parse("package:" + context.packageName)
                ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                context.startActivity(intent)
                "ERROR:インストールの許可が必要です。開いた設定画面でToribakoに許可してから、もう一度更新を押してください"
            } catch (e: Throwable) {
                "ERROR:インストールの許可が必要です。端末の設定でToribakoに「不明なアプリのインストール」を許可してください"
            }
        }
        return try {
            val uri = FileProvider.getUriForFile(
                context,
                context.packageName + ".fileprovider",
                file
            )
            val intent = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(uri, "application/vnd.android.package-archive")
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            context.startActivity(intent)
            "インストール画面を開きました。署名が今のアプリと違う場合はインストールできません"
        } catch (e: Throwable) {
            "ERROR:${sanitize(e.message) ?: "インストール画面を開けませんでした"}"
        }
    }

    /**
     * アプリ専用フォルダの完了ファイルをDownloads/Toribakoへ公開する。
     * 成功なら表示用の場所（例: Downloads/Toribako/名前）、失敗なら "ERROR:..."。
     */
    @JvmStatic
    fun publishToDownloads(path: String): String {
        val context = appContext ?: return "ERROR:エンジンが初期化されていません"
        val file = File(path)
        if (!file.isFile) return "ERROR:ファイルが見つかりません"
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) {
            return "ERROR:このAndroidの版ではDownloadsへ公開できません"
        }
        return try {
            val resolver = context.contentResolver
            val extension = file.extension.lowercase()
            val mime = MimeTypeMap.getSingleton().getMimeTypeFromExtension(extension)
                ?: "application/octet-stream"
            val values = ContentValues().apply {
                put(MediaStore.Downloads.DISPLAY_NAME, file.name)
                put(MediaStore.Downloads.MIME_TYPE, mime)
                put(
                    MediaStore.Downloads.RELATIVE_PATH,
                    Environment.DIRECTORY_DOWNLOADS + "/Toribako"
                )
                put(MediaStore.Downloads.IS_PENDING, 1)
            }
            val uri: Uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)
                ?: return "ERROR:Downloadsへ登録できませんでした"
            try {
                resolver.openOutputStream(uri)?.use { output ->
                    file.inputStream().use { input -> input.copyTo(output) }
                } ?: throw IllegalStateException("書き込み先を開けませんでした")
                values.clear()
                values.put(MediaStore.Downloads.IS_PENDING, 0)
                resolver.update(uri, values, null, null)
            } catch (e: Throwable) {
                resolver.delete(uri, null, null)
                throw e
            }
            "Downloads/Toribako/${file.name}"
        } catch (e: Throwable) {
            "ERROR:${sanitize(e.message) ?: "公開に失敗しました"}"
        }
    }

    /**
     * クリップボードのテキストを読む。WebViewのnavigator.clipboardは
     * Androidで権限により読めないことがあるため、ネイティブ側で読む
     * （SealもAndroidのClipboardManagerで読んでいる）。
     * 読んだ内容は保存も送信もしない。空なら空文字。
     */
    @JvmStatic
    fun readClipboard(): String {
        val context = appContext ?: return ""
        return try {
            val manager =
                context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                    ?: return ""
            val clip = manager.primaryClip ?: return ""
            if (clip.itemCount == 0) return ""
            clip.getItemAt(0).coerceToText(context)?.toString()?.take(8192) ?: ""
        } catch (e: Throwable) {
            ""
        }
    }

    /** 共有メニューから受け取ったテキストを保持する。 */
    @JvmStatic
    fun setSharedText(text: String?) {
        sharedText = text?.take(8192)
    }

    /** 共有テキストを取り出す（1回だけ）。URLらしい部分だけを返す。 */
    @JvmStatic
    fun takeSharedText(): String {
        val text = sharedText ?: return ""
        sharedText = null
        val match = Regex("""https?://[^\s]+""").find(text) ?: return ""
        return match.value.trimEnd(')', ']', '}', '>', '"', '\'')
    }

    private fun isImportantLine(line: String): Boolean =
        line.contains("Destination:") || line.contains("Merging formats into") ||
            line.contains("has already been downloaded") || line.startsWith("ERROR:")

    private fun enqueue(job: Job, line: String) {
        // 進捗行だけ上限で切り捨てる。情報JSONはこの経路を通らない。
        val trimmed = if (line.length > MAX_LINE_CHARS) line.take(MAX_LINE_CHARS) else line
        synchronized(job.lines) {
            if (job.lines.size >= MAX_QUEUED_LINES) {
                // 満杯時は、保存先などの重要行を優先して残し、
                // 重要でない古い行から捨てる。
                val dropIndex = job.lines.indexOfFirst { !isImportantLine(it) }
                if (dropIndex >= 0) {
                    job.lines.removeAt(dropIndex)
                } else if (!isImportantLine(trimmed)) {
                    return
                } else {
                    job.lines.removeFirst()
                }
            }
            job.lines.addLast(trimmed)
        }
    }

    /**
     * Android向けの引数調整。
     * aria2cは同梱バイナリ名 `libaria2c.so` のまま渡す。実パスへ書き換えると
     * ライブラリ側のCA証明書引数の判定に当たらず、引数の接頭辞を
     * `libaria2c.so:` へ変えるとyt-dlp側の名前照合（`aria2c:`）に当たらない。
     * 安全固定引数（--ignore-config等）はRust側が付けたものをそのまま使う。
     */
    private fun adjustArgsForAndroid(args: List<String>): List<String> {
        val result = args.toMutableList()
        for (i in result.indices) {
            if (result[i] == "--external-downloader" && i + 1 < result.size && result[i + 1] == "aria2c") {
                result[i + 1] = "libaria2c.so"
            }
            // --external-downloader-args の "aria2c:" 接頭辞はそのまま残す。
        }
        return result
    }

    /** 例外文から制御文字を取り除き、長さを制限する。URL等は含めない前提の保険。 */
    private fun sanitize(message: String?): String? {
        val cleaned = message
            ?.filter { !it.isISOControl() || it == '\n' || it == '\t' }
            ?.trim()
            ?.take(500)
        return cleaned?.takeIf { it.isNotEmpty() }
    }
}

/**
 * ダウンロード中のフォアグラウンドサービス。
 * 画面を閉じても作業が止まらないようにし、通知からキャンセルできる。
 */
class DownloadService : Service() {
    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val processId = intent?.getStringExtra(EXTRA_PROCESS_ID) ?: ""
        when (intent?.action) {
            ACTION_CANCEL -> {
                if (processId.isNotEmpty()) ToribakoEngine.cancel(processId)
            }
            ACTION_STOP -> {
                active.remove(processId)
                if (active.isEmpty()) stopForeground(STOP_FOREGROUND_REMOVE)
                if (active.isEmpty()) stopSelf()
            }
            else -> {
                if (processId.isNotEmpty()) active.add(processId)
                startForegroundCompat(buildNotification(this, processId, -1))
            }
        }
        return START_NOT_STICKY
    }

    private fun startForegroundCompat(notification: Notification) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(
                NOTIFICATION_ID,
                notification,
                ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC
            )
        } else {
            startForeground(NOTIFICATION_ID, notification)
        }
    }

    companion object {
        private const val CHANNEL_ID = "downloads"
        private const val NOTIFICATION_ID = 1001
        private const val EXTRA_PROCESS_ID = "processId"
        private const val ACTION_CANCEL = "dev.toribako.provisional.CANCEL_DOWNLOAD"
        private const val ACTION_STOP = "dev.toribako.provisional.STOP_DOWNLOAD"
        private val active = ConcurrentHashMap.newKeySet<String>()

    fun buildNotification(context: Context, processId: String, percent: Int, paused: Boolean = false): Notification {
        val manager = context.getSystemService(NotificationManager::class.java)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            manager.createNotificationChannel(
                NotificationChannel(CHANNEL_ID, "ダウンロード", NotificationManager.IMPORTANCE_LOW)
            )
        }
        val openIntent = PendingIntent.getActivity(
            context,
            0,
            Intent(context, MainActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE
        )
        val cancelIntent = PendingIntent.getService(
            context,
            processId.hashCode(),
            Intent(context, DownloadService::class.java).apply {
                action = ACTION_CANCEL
                putExtra(EXTRA_PROCESS_ID, processId)
            },
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        )
        val builder = NotificationCompat.Builder(context, CHANNEL_ID)
            .setSmallIcon(android.R.drawable.stat_sys_download)
            .setContentTitle("Toribako")
            .setContentText(if (paused) "一時停止中" else if (percent in 0..100) "ダウンロード中 $percent%" else "ダウンロード中")
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setContentIntent(openIntent)
            .addAction(android.R.drawable.ic_menu_close_clear_cancel, "キャンセル", cancelIntent)
        if (percent in 0..100) {
            builder.setProgress(100, percent, false)
        } else {
            builder.setProgress(0, 0, true)
        }
        return builder.build()
    }
        @Volatile private var lastPercent = -1
        @Volatile private var lastUpdateAt = 0L

        fun start(context: Context, processId: String) {
            val intent = Intent(context, DownloadService::class.java)
                .putExtra(EXTRA_PROCESS_ID, processId)
            try {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    context.startForegroundService(intent)
                } else {
                    context.startService(intent)
                }
            } catch (e: Throwable) {
                // 背面からの開始制限等で失敗しても、ダウンロード自体は続ける。
            }
        }

        fun stop(context: Context, processId: String) {
            val intent = Intent(context, DownloadService::class.java).apply {
                action = ACTION_STOP
                putExtra(EXTRA_PROCESS_ID, processId)
            }
            try {
                context.startService(intent)
            } catch (e: Throwable) {
                // サービスが動いていなければ何もしない。
            }
        }

        fun updateProgress(context: Context, processId: String, percent: Int, paused: Boolean = false) {
            val now = System.currentTimeMillis()
            if (!paused && percent == lastPercent || now - lastUpdateAt < 1000) return
            lastPercent = percent
            lastUpdateAt = now
            val manager = context.getSystemService(NotificationManager::class.java)
            manager.notify(NOTIFICATION_ID, buildNotification(context, processId, percent, paused))
        }
    }
}
