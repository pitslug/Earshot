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

# Recording (T10.3): the JVM finds CaptureService's native methods by class and method name
# (earshot-capture-android's android.rs), so R8 keeps both.
-keep class io.github.pitslug.earshot.CaptureService {
    native <methods>;
}

# The vault (T10.5bb): Rust calls SafDocuments' static functions by class and name over JNI, and
# the JVM finds its native init the same way (earshot-vault-android's android.rs and bridge.rs),
# so R8 keeps the class, its static functions and their names.
-keep class io.github.pitslug.earshot.SafDocuments {
    public static <methods>;
}
