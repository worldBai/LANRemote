# Keep JNI gateway and all Rust -> Kotlin callback / external signatures intact under R8.
-keep class com.lanremote.app.bridge.NativeBridge { *; }
-keep class com.lanremote.app.host.RemoteControlAccessibilityService { *; }
-keep class com.lanremote.app.host.ScreenCaptureService { *; }

-keepattributes *Annotation*,Signature,InnerClasses,EnclosingMethod
