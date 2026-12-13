package dev.switchemu;

/** JNI bridge to the Rust emulator core (libswitchemu.so). */
final class Native {
    static { System.loadLibrary("switchemu"); }
    /** nce = run guest code natively on the phone's ARM64 CPU (fast); false = interpreter (safe). */
    static native boolean start(String nroPath, String sdmcDir, boolean nce);
    static native void stop();
    static native boolean isRunning();
    static native void setButtons(long buttons);
    /** Copies the newest frame into out (1280*720 ARGB) when newer than seen; returns frame number. */
    static native long getFrame(int[] out, long seen);
    static native String getLog();
}
