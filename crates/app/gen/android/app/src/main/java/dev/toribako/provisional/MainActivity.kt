package dev.toribako.provisional

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Color
import android.os.Build
import android.os.Bundle
import android.widget.Button
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import androidx.activity.enableEdgeToEdge
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat

class MainActivity : TauriActivity() {
  override fun onCreate(savedInstanceState: Bundle?) {
    try {
      enableEdgeToEdge()
      super.onCreate(savedInstanceState)
    } catch (error: Throwable) {
      // 起動直後に真っ黒のまま落ちる形を避け、理由とログの場所を見せる。
      CrashLog.write(this, "MainActivity.onCreate", error)
      showStartupError(error)
      return
    }
    // yt-dlpエンジン（Python等の展開）は時間がかかるため、起動直後から裏で始める。
    ToribakoEngine.init(this)
    handleSharedIntent(intent)
    requestNotificationPermission()
  }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    setIntent(intent)
    handleSharedIntent(intent)
  }

  /** 共有メニューから受け取ったテキストを保持し、画面が取りに来るまで置く。 */
  private fun handleSharedIntent(intent: Intent?) {
    if (intent?.action == Intent.ACTION_SEND && intent.type == "text/plain") {
      ToribakoEngine.setSharedText(intent.getStringExtra(Intent.EXTRA_TEXT))
    }
  }

  /** ダウンロード通知のため。拒否されてもダウンロード自体は動く。 */
  private fun requestNotificationPermission() {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return
    if (ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS)
        == PackageManager.PERMISSION_GRANTED) return
    ActivityCompat.requestPermissions(
        this, arrayOf(Manifest.permission.POST_NOTIFICATIONS), 1001)
  }

  /** 起動に失敗したときの案内画面。ログは利用者が送れる場所へ保存済み。 */
  private fun showStartupError(error: Throwable) {
    val density = resources.displayMetrics.density
    fun dp(value: Int) = (value * density).toInt()
    val message = TextView(this).apply {
      text =
          "Toribakoの起動に失敗しました。\n\n" +
              "${error.javaClass.simpleName}: ${error.message ?: ""}\n\n" +
              "詳しい記録を次の場所へ保存しました。\n" +
              "${CrashLog.logFile(this@MainActivity).absolutePath}\n\n" +
              "この画面かログファイルを送ってもらえると、原因を調べられます。"
      textSize = 16f
      setTextColor(Color.rgb(0xE6, 0xE9, 0xF0))
      setPadding(dp(24), dp(48), dp(24), dp(24))
    }
    val close = Button(this).apply {
      text = "閉じる"
      setOnClickListener { finish() }
    }
    val layout = LinearLayout(this).apply {
      orientation = LinearLayout.VERTICAL
      setBackgroundColor(Color.rgb(0x0D, 0x11, 0x17))
      addView(message)
      addView(
          close,
          LinearLayout.LayoutParams(
                  LinearLayout.LayoutParams.WRAP_CONTENT,
                  LinearLayout.LayoutParams.WRAP_CONTENT)
              .apply { leftMargin = dp(24) })
    }
    setContentView(ScrollView(this).apply { addView(layout) })
  }
}
