// Default libnx init (sm, set:sys, applet, hid, fs) + threads, mutex, condvar.
#include <switch.h>
#include <stdio.h>
#include <string.h>

static void out(const char *s) { svcOutputDebugString(s, strlen(s)); }

static Mutex mtx; static CondVar cv;
static volatile int counter = 0, done = 0;

static void worker(void *arg) {
    int id = (int)(uintptr_t)arg;
    for (int i = 0; i < 1000; i++) {
        mutexLock(&mtx); counter++; mutexUnlock(&mtx);
        if (i % 250 == 0) svcSleepThread(0);
    }
    mutexLock(&mtx); done++; condvarWakeAll(&cv); mutexUnlock(&mtx);
    char b[64]; snprintf(b, sizeof b, "worker %d finished\n", id); out(b);
}

int main(int argc, char **argv) {
    char b[128];
    snprintf(b, sizeof b, "hello after full libnx init! hosversion=%u.%u.%u argv0=%s\n",
        HOSVER_MAJOR(hosversionGet()), HOSVER_MINOR(hosversionGet()), HOSVER_MICRO(hosversionGet()), argc ? argv[0] : "?");
    out(b);
    mutexInit(&mtx); condvarInit(&cv);
    Thread t[4];
    for (int i = 0; i < 4; i++) {
        Result rc = threadCreate(&t[i], worker, (void*)(uintptr_t)i, NULL, 0x10000, 0x2C, -2);
        if (R_FAILED(rc)) { snprintf(b, sizeof b, "threadCreate failed %x\n", rc); out(b); return 1; }
        threadStart(&t[i]);
    }
    mutexLock(&mtx);
    while (done < 4) condvarWait(&cv, &mtx);
    mutexUnlock(&mtx);
    for (int i = 0; i < 4; i++) { threadWaitForExit(&t[i]); threadClose(&t[i]); }
    snprintf(b, sizeof b, "counter = %d (expected 4000)\n", counter); out(b);
    u64 t0 = armGetSystemTick(); svcSleepThread(1000000); u64 t1 = armGetSystemTick();
    snprintf(b, sizeof b, "sleep 1ms took %llu ticks\n", (unsigned long long)(t1 - t0)); out(b);
    return 0;
}
