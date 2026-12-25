# Add project specific ProGuard rules here.
# You can control the set of applied configuration files using the
# proguardFiles setting in build.gradle.
#
# For more details, see
#   http://developer.android.com/guide/developing/tools/proguard.html

# If your project uses WebView with JS, uncomment the following
# and specify the fully qualified class name to the JavaScript interface
# class:
#-keepclassmembers class fqcn.of.javascript.interface.for.webview {
#   public *;
#}

# Uncomment this to preserve the line number information for
# debugging stack traces.
#-keepattributes SourceFile,LineNumberTable

# If you keep the line number information, uncomment this to
# hide the original source file name.
#-renamesourcefileattribute SourceFile
# Toribako: Rust側（JNI）とTauri/wryはクラス名・メソッド名を文字列で引くため、
# R8の難読化・削除で名前が変わると起動直後に落ちる。関係する範囲は名前を残す。
# （0.1.0ではToribakoEngineやapp.tauriのメソッド名が書き換わり、実機で
#   起動直後に停止を繰り返した疑いがあるため追加した）
-keep class dev.toribako.provisional.** { *; }
-keep class app.tauri.** { *; }
-keep class com.yausername.** { *; }
-keepattributes *Annotation*,Signature,InnerClasses,EnclosingMethod
-keepclasseswithmembernames class * {
    native <methods>;
}

# 0.1.1実機: エンジン初期化でExceptionInInitializerError。
# YoutubeDLの静的初期化はJackson ObjectMapper生成を含み、Jackson/commonsは
# 反射・ServiceLoaderで名前を引く。Sealも難読化自体を切っており
# （-dontobfuscate + com.yausername/commons-compressのkeep）、同じ形に寄せる。
-dontobfuscate
-keep class com.fasterxml.jackson.** { *; }
-keep class org.apache.commons.io.** { *; }
-keep class org.apache.commons.compress.** { *; }
-dontwarn com.fasterxml.jackson.**
-dontwarn org.apache.commons.**
-dontwarn java.beans.**
-dontwarn javax.xml.**
