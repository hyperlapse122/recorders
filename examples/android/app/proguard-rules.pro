# The generated bindings call the Rust library through JNA, which uses reflection.
-dontwarn java.awt.**
-keep class com.sun.jna.** { *; }
-keep class uniffi.** extends com.sun.jna.Structure { *; }
-keep interface uniffi.** extends com.sun.jna.Callback { *; }
-keep interface uniffi.** extends com.sun.jna.Library { *; }
