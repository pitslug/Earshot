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

# Thermal and power readings (T10.4e): the JVM finds DeviceReadings.nativeInit by name, and
# earshot-device-android's android.rs calls thermalStatus, plugged and nativeLibraryDir (T10.4)
# by name, so R8 keeps all four and the class name.
-keep class io.github.pitslug.earshot.DeviceReadings {
    native <methods>;
    public static int thermalStatus(android.content.Context);
    public static int plugged(android.content.Context);
    public static java.lang.String nativeLibraryDir(android.content.Context);
}

# The vault (T10.5bb): Rust calls SafDocuments' static functions by class and name over JNI, and
# the JVM finds its native init the same way (earshot-vault-android's android.rs and bridge.rs),
# so R8 keeps the class, its static functions and their names.
-keep class io.github.pitslug.earshot.SafDocuments {
    public static <methods>;
}

# The phone's secrets (T10.8c): Rust calls KeystoreSecrets' static functions by class and name over
# JNI, and the JVM finds its native init the same way (earshot-keystore-android's android.rs and
# bridge.rs), so R8 keeps the class, its static functions and their names.
-keep class io.github.pitslug.earshot.KeystoreSecrets {
    public static <methods>;
}

# Background sync (T10.8vb): WorkManager makes BackgroundSync by its class name with its
# (Context, WorkerParameters) constructor, the JVM finds its native nativeInit and nativePass by
# class and method name, and Rust calls its static schedule and cancel by name over JNI
# (earshot-android's background_jni.rs), so R8 keeps the class, the constructor, the native
# methods and the two static ones.
-keep class io.github.pitslug.earshot.BackgroundSync {
    public <init>(android.content.Context, androidx.work.WorkerParameters);
    native <methods>;
    public static void schedule(android.content.Context);
    public static void cancel(android.content.Context);
}