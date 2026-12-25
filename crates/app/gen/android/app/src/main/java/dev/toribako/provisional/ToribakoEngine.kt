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
import java.io.FileOutputStream
import java.util.concurrent.ConcurrentHashMap
import java.util.zip.ZipFile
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
        // 抽出中の作業行。情報JSONとは分けてRust側へ渡す。
        val activityLines = ArrayDeque<String>()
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
                // 同梱版が新しくなっていたら入れ替え、版記録を実ファイルへ合わせる。
                try {
                    reconcileYtDlp(context.applicationContext)
                } catch (e: Throwable) {
                    // 照合に失敗しても通常のダウンロードは続けられる。
                }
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

    /**
     * 現在使っているyt-dlpの版。実ファイルのversion.pyを優先し、
     * 初回で版記録が空でも同梱版を返す。
     */
    @JvmStatic
    fun version(): String {
        val context = appContext ?: return ""
        return try {
            val current = File(ytDlpDir(context), "yt-dlp")
            readVersionPy(current)
                ?: YoutubeDL.getInstance().versionName(context)?.takeIf { it.isNotEmpty() }
                ?: bundledYtDlpVersion(context)
                ?: ""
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
                        if (!line.isNullOrBlank()) {
                            if (!isInfoRequest) {
                                enqueue(job, line)
                            } else if (!line.trimStart().startsWith("{")) {
                                // 情報取得中の抽出行は、JSONとは分けて届ける。
                                // 巨大なJSON行はここへ入れない（二重配送防止）。
                                enqueueActivity(job, line)
                            }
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
        val activityLines = JSONArray()
        synchronized(job.activityLines) {
            while (job.activityLines.isNotEmpty()) {
                activityLines.put(job.activityLines.removeFirst())
            }
        }
        val result = JSONObject()
            .put("done", job.done)
            .put("exitCode", job.exitCode)
            .put("lines", lines)
            .put("activityLines", activityLines)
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
        val context = appContext ?: return "ERROR:PATH:エンジンが初期化されていません"
        val source = File(path)
        if (!source.isFile) return "ERROR:NOT_FOUND:更新ファイルが見つかりません"
        // Rust側の更新保存先はTauriのapp_data_dir配下で、FileProviderの
        // files-path（filesDir）外になる場合がある。既存ファイルも含め、
        // インストール直前にfilesDir/updatesへコピーしてURI化できる場所へ寄せる。
        val file = try {
            prepareInstallFile(context, source)
        } catch (e: Throwable) {
            return "ERROR:PATH:更新ファイルをインストール用の場所へ準備できませんでした"
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
            !context.packageManager.canRequestPackageInstalls()
        ) {
            return try {
                val intent = Intent(
                    Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                    AndroidUri.parse("package:" + context.packageName)
                ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                context.startActivity(intent)
                "ERROR:PERMISSION:インストールの許可が必要です。開いた設定画面でToribakoに許可してから、もう一度更新を押してください"
            } catch (e: Throwable) {
                "ERROR:PERMISSION:インストールの許可が必要です。端末の設定でToribakoに「不明なアプリのインストール」を許可してください"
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
        } catch (e: IllegalArgumentException) {
            // FileProviderのpaths外など、保存場所の設定問題。権限不足と区別する。
            "ERROR:PATH:更新ファイルの保存場所をインストール画面へ渡せませんでした"
        } catch (e: Throwable) {
            "ERROR:OTHER:インストール画面を開けませんでした"
        }
    }

    private fun prepareInstallFile(context: Context, source: File): File {
        val canonicalSource = source.canonicalFile
        val roots = listOfNotNull(
            context.filesDir,
            context.cacheDir,
            context.getExternalFilesDir(null)
        ).map { it.canonicalFile }
        if (roots.any { root -> canonicalSource.path.startsWith(root.path + File.separator) }) {
            return canonicalSource
        }
        val dir = File(context.filesDir, "updates")
        if (!dir.isDirectory && !dir.mkdirs()) {
            throw IllegalStateException("updates directory unavailable")
        }
        val target = File(dir, canonicalSource.name)
        if (target.canonicalFile == canonicalSource) return target
        val temp = File(dir, canonicalSource.name + ".installing")
        if (temp.exists() && !temp.delete()) {
            throw IllegalStateException("temporary update file unavailable")
        }
        canonicalSource.inputStream().use { input ->
            FileOutputStream(temp).use { output -> input.copyTo(output) }
        }
        if (temp.length() != canonicalSource.length()) {
            temp.delete()
            throw IllegalStateException("copied update file size mismatch")
        }
        if (target.exists() && !target.delete()) {
            temp.delete()
            throw IllegalStateException("existing update file unavailable")
        }
        if (!temp.renameTo(target)) {
            temp.delete()
            throw IllegalStateException("update file move failed")
        }
        return target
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

    private fun enqueueActivity(job: Job, line: String) {
        val trimmed = if (line.length > MAX_LINE_CHARS) line.take(MAX_LINE_CHARS) else line
        synchronized(job.activityLines) {
            if (job.activityLines.size >= MAX_QUEUED_LINES) {
                job.activityLines.removeFirst()
            }
            job.activityLines.addLast(trimmed)
        }
    }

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

    // -------------------------------------------------------------------
    // yt-dlp検証付き更新の入れ替え側。
    // 取得と署名・チェックサム検証はRust側が済ませ、ここは
    // 同じフォルダ内でのrename、1世代保持、動作確認、復旧だけを持つ。
    // youtubedl-androidの検証なし更新（updateYoutubeDL）は使わない。
    // -------------------------------------------------------------------

    private val ytDlpLock = Any()

    @Volatile
    private var cachedBundledVersion: String? = null

    private fun ytDlpDir(context: Context): File =
        File(context.noBackupFilesDir, "youtubedl-android/yt-dlp").apply { mkdirs() }

    private fun ytDlpPrefs(context: Context) =
        context.getSharedPreferences("youtubedl-android", Context.MODE_PRIVATE)

    /** zipimportファイル内の yt_dlp/version.py から版を読む。 */
    private fun readVersionPy(file: File): String? {
        if (!file.isFile) return null
        return try {
            ZipFile(file).use { zip ->
                val entry = zip.getEntry("yt_dlp/version.py") ?: return null
                val text = zip.getInputStream(entry).use { input ->
                    String(input.readBytes().take(8192).toByteArray(), Charsets.UTF_8)
                }
                Regex("""__version__\s*=\s*'([^']+)'""").find(text)?.groupValues?.get(1)
            }
        } catch (e: Throwable) {
            null
        }
    }

    private fun extractBundledYtDlp(context: Context, dest: File) {
        context.resources.openRawResource(com.yausername.youtubedl_android.R.raw.ytdlp)
            .use { input ->
                FileOutputStream(dest).use { output ->
                    input.copyTo(output)
                    output.fd.sync()
                }
            }
    }

    /** アプリ同梱yt-dlpの版（rawリソースのversion.py）。 */
    private fun bundledYtDlpVersion(context: Context): String? {
        cachedBundledVersion?.let { return it }
        val temp = File(context.cacheDir, "toribako-bundled-ytdlp-check")
        val version = try {
            extractBundledYtDlp(context, temp)
            readVersionPy(temp)
        } catch (e: Throwable) {
            null
        } finally {
            temp.delete()
        }
        cachedBundledVersion = version
        return version
    }

    private fun compareYtDlpVersions(left: String, right: String): Int {
        val leftParts = left.split(".").map { it.toLongOrNull() ?: 0L }
        val rightParts = right.split(".").map { it.toLongOrNull() ?: 0L }
        for (index in 0 until maxOf(leftParts.size, rightParts.size)) {
            val diff = (leftParts.getOrElse(index) { 0L })
                .compareTo(rightParts.getOrElse(index) { 0L })
            if (diff != 0) return diff
        }
        return 0
    }

    private fun writeYtDlpPrefs(
        context: Context,
        version: String,
        name: String,
        source: String,
        previousVersion: String?
    ) {
        ytDlpPrefs(context).edit()
            .putString("dlpVersion", version)
            .putString("dlpVersionName", name)
            .putString("toribakoSource", source)
            .putString("toribakoPrevVersion", previousVersion ?: "")
            .apply()
    }

    /**
     * 入れ替え後の動作確認。通信なしで `--version` だけを30秒以内に実行する。
     * 安全固定引数は外さない。
     */
    private fun verifyYtDlpVersion(expected: String): Boolean {
        val processId = "toribako-ytdlp-verify-${System.nanoTime()}"
        var output: String? = null
        val worker = thread(name = "toribako-ytdlp-verify") {
            try {
                val request = YoutubeDLRequest(emptyList())
                request.addCommands(
                    listOf(
                        "--ignore-config",
                        "--no-plugin-dirs",
                        "--no-remote-components",
                        "--version"
                    )
                )
                val response = YoutubeDL.getInstance().execute(request, processId)
                output = response.out?.trim()
            } catch (e: Throwable) {
                output = null
            }
        }
        worker.join(30_000)
        if (worker.isAlive) {
            try {
                YoutubeDL.getInstance().destroyProcessById(processId)
            } catch (e: Throwable) {
                // 止められなくても、確認失敗として扱う。
            }
            worker.join(5_000)
            return false
        }
        val actual = output ?: return false
        return actual == expected || actual.startsWith(expected)
    }

    /**
     * 検証済みファイルを現在のyt-dlpへ入れ替える。
     * 現行は yt-dlp.prev へ1世代保持し、動作確認に失敗したら戻す。
     * 成功なら空文字、失敗なら "ERROR:..."。
     */
    private fun swapInYtDlp(
        context: Context,
        source: File,
        version: String,
        name: String,
        sourceLabel: String
    ): String {
        synchronized(ytDlpLock) {
            val sourceVersion = readVersionPy(source)
                ?: return "ERROR:取得したyt-dlpの版を読めませんでした"
            if (sourceVersion != version) {
                return "ERROR:取得したyt-dlpの版が一致しないため、更新を止めました"
            }
            val dir = ytDlpDir(context)
            val current = File(dir, "yt-dlp")
            val previous = File(dir, "yt-dlp.prev")
            val incoming = File(dir, "yt-dlp.new")
            val previousVersion = readVersionPy(current)
            try {
                source.inputStream().use { input ->
                    FileOutputStream(incoming).use { output ->
                        input.copyTo(output)
                        output.fd.sync()
                    }
                }
                if (current.exists()) {
                    previous.delete()
                    if (!current.renameTo(previous)) {
                        current.inputStream().use { input ->
                            FileOutputStream(previous).use { output -> input.copyTo(output) }
                        }
                        current.delete()
                    }
                }
                if (!incoming.renameTo(current)) {
                    incoming.inputStream().use { input ->
                        FileOutputStream(current).use { output ->
                            input.copyTo(output)
                            output.fd.sync()
                        }
                    }
                    incoming.delete()
                }
            } catch (e: Throwable) {
                incoming.delete()
                return "ERROR:yt-dlpの入れ替えに失敗しました"
            }
            writeYtDlpPrefs(context, version, name, sourceLabel, previousVersion)
            if (!verifyYtDlpVersion(version)) {
                // 動作確認に失敗したら、前の版へ戻す。
                current.delete()
                if (previous.exists()) {
                    if (!previous.renameTo(current)) {
                        previous.inputStream().use { input ->
                            FileOutputStream(current).use { output -> input.copyTo(output) }
                        }
                        previous.delete()
                    }
                }
                val restored = previousVersion ?: bundledYtDlpVersion(context) ?: version
                writeYtDlpPrefs(
                    context,
                    restored,
                    "yt-dlp $restored",
                    if (restored == bundledYtDlpVersion(context)) "bundled" else "previous",
                    null
                )
                return "ERROR:入れ替え後の動作確認に失敗したため、前の版へ戻しました"
            }
            return ""
        }
    }

    /**
     * 起動時の照合。アプリ更新で同梱版が新しくなっていたら入れ替え、
     * 版記録（prefs）を実ファイルへ合わせる。利用者が意図して
     * 前の版へ戻した場合（同梱版が変わっていない）は上書きしない。
     */
    private fun reconcileYtDlp(context: Context) {
        val dir = ytDlpDir(context)
        val current = File(dir, "yt-dlp")
        if (!current.exists()) return
        var actual = readVersionPy(current) ?: return
        val bundled = bundledYtDlpVersion(context) ?: return
        val prefs = ytDlpPrefs(context)
        val lastBundled = prefs.getString("toribakoBundledVersion", "") ?: ""
        if (lastBundled != bundled && compareYtDlpVersions(bundled, actual) > 0) {
            val temp = File(context.cacheDir, "toribako-bundled-ytdlp")
            try {
                extractBundledYtDlp(context, temp)
                if (swapInYtDlp(context, temp, bundled, "yt-dlp $bundled", "bundled").isEmpty()) {
                    actual = bundled
                }
            } finally {
                temp.delete()
            }
        }
        val source = prefs.getString("toribakoSource", "")?.takeIf { it.isNotEmpty() }
            ?: if (actual == bundled) "bundled" else "updated"
        prefs.edit()
            .putString("dlpVersion", actual)
            .putString("dlpVersionName", "yt-dlp $actual")
            .putString("toribakoSource", source)
            .putString("toribakoBundledVersion", bundled)
            .apply()
    }

    /** yt-dlp入れ替えまわりの状態をJSONで返す。 */
    @JvmStatic
    fun ytDlpInfo(): String {
        val context = appContext
            ?: return JSONObject().put("error", "エンジンが初期化されていません").toString()
        val dir = ytDlpDir(context)
        val current = File(dir, "yt-dlp")
        val previous = File(dir, "yt-dlp.prev")
        val bundled = bundledYtDlpVersion(context)
        val currentVersion = readVersionPy(current)
            ?: ytDlpPrefs(context).getString("dlpVersionName", "")
                ?.removePrefix("yt-dlp ")?.takeIf { it.isNotEmpty() }
            ?: bundled
        val previousVersion = readVersionPy(previous)
        val storedSource = ytDlpPrefs(context).getString("toribakoSource", "")
        val source = when {
            currentVersion != null && currentVersion == bundled -> "bundled"
            !storedSource.isNullOrEmpty() -> storedSource
            currentVersion != null && bundled != null &&
                compareYtDlpVersions(currentVersion, bundled) > 0 -> "updated"
            else -> "unknown"
        }
        return JSONObject()
            .put("currentVersion", currentVersion ?: "")
            .put("source", source)
            .put("bundledVersion", bundled ?: "")
            .put("previousVersion", previousVersion ?: "")
            .put("hasPrevious", previous.exists() && previousVersion != null)
            .toString()
    }

    /** Rust側で検証済みのyt-dlpファイルを入れ替える。 */
    @JvmStatic
    fun ytDlpInstall(path: String, version: String, name: String): String {
        val context = appContext ?: return "ERROR:エンジンが初期化されていません"
        if (!initLatch.await(60, TimeUnit.SECONDS)) {
            return "ERROR:エンジンの初期化が終わっていません"
        }
        initError?.let { return "ERROR:$it" }
        val file = File(path)
        if (!file.isFile) return "ERROR:取得したyt-dlpが見つかりません"
        return swapInYtDlp(context, file, version, name, "updated")
    }

    /** yt-dlpを1世代前の版へ戻す。動作確認に失敗したら元へ戻す。 */
    @JvmStatic
    fun ytDlpRollback(): String {
        val context = appContext ?: return "ERROR:エンジンが初期化されていません"
        if (!initLatch.await(60, TimeUnit.SECONDS)) {
            return "ERROR:エンジンの初期化が終わっていません"
        }
        initError?.let { return "ERROR:$it" }
        synchronized(ytDlpLock) {
            val dir = ytDlpDir(context)
            val current = File(dir, "yt-dlp")
            val previous = File(dir, "yt-dlp.prev")
            val previousVersion = readVersionPy(previous)
                ?: return "ERROR:戻せる前の版がありません"
            val currentVersion = readVersionPy(current)
            val swap = File(dir, "yt-dlp.swap")
            try {
                swap.delete()
                if (current.exists() && !current.renameTo(swap)) {
                    return "ERROR:yt-dlpを戻す準備に失敗しました"
                }
                if (!previous.renameTo(current)) {
                    swap.renameTo(current)
                    return "ERROR:yt-dlpを戻せませんでした"
                }
                if (swap.exists()) {
                    swap.renameTo(previous)
                }
            } catch (e: Throwable) {
                return "ERROR:yt-dlpを戻せませんでした"
            }
            writeYtDlpPrefs(
                context,
                previousVersion,
                "yt-dlp $previousVersion",
                "previous",
                currentVersion
            )
            if (!verifyYtDlpVersion(previousVersion)) {
                // 元の版へ戻し直す。
                val failed = File(dir, "yt-dlp.failed")
                failed.delete()
                current.renameTo(failed)
                previous.renameTo(current)
                failed.renameTo(previous)
                if (currentVersion != null) {
                    writeYtDlpPrefs(
                        context,
                        currentVersion,
                        "yt-dlp $currentVersion",
                        "updated",
                        previousVersion
                    )
                }
                return "ERROR:前の版の動作確認に失敗したため、元の版へ戻しました"
            }
            return ""
        }
    }

    /** yt-dlpをアプリ同梱版へ戻す。 */
    @JvmStatic
    fun ytDlpRestoreBundled(): String {
        val context = appContext ?: return "ERROR:エンジンが初期化されていません"
        if (!initLatch.await(60, TimeUnit.SECONDS)) {
            return "ERROR:エンジンの初期化が終わっていません"
        }
        initError?.let { return "ERROR:$it" }
        val bundled = bundledYtDlpVersion(context)
            ?: return "ERROR:同梱yt-dlpの版を読めませんでした"
        val temp = File(context.cacheDir, "toribako-bundled-ytdlp")
        return try {
            extractBundledYtDlp(context, temp)
            swapInYtDlp(context, temp, bundled, "yt-dlp $bundled", "bundled")
        } catch (e: Throwable) {
            "ERROR:同梱版へ戻せませんでした"
        } finally {
            temp.delete()
        }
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
