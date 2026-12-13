// Startup services a retail game uses, exercised through libnx. Run as an NSO (application).
#include <switch.h>
#include <stdio.h>
#include <string.h>
#include <stdarg.h>

static void out(const char *fmt, ...) {
    char b[256]; va_list a; va_start(a, fmt); vsnprintf(b, sizeof b, fmt, a); va_end(a);
    svcOutputDebugString(b, strlen(b));
}

int main(int argc, char **argv) {
    Result rc;
    // account
    rc = accountInitialize(AccountServiceType_Application);
    s32 users = 0; accountGetUserCount(&users);
    AccountUid uid = {0}, pre = {0};
    accountGetLastOpenedUser(&uid);
    Result prc = accountGetPreselectedUser(&pre);
    AccountProfile prof; AccountUserData ud; AccountProfileBase pb;
    memset(&pb, 0, sizeof pb);
    if (R_SUCCEEDED(accountGetProfile(&prof, uid))) { accountProfileGet(&prof, &ud, &pb); accountProfileClose(&prof); }
    out("account rc=0x%x users=%d nick=%s preselected=%s\n", rc, users, pb.nickname,
        R_SUCCEEDED(prc) && memcmp(&pre, &uid, sizeof uid) == 0 ? "same" : "no");
    // time
    rc = timeInitialize();
    u64 now = 0; timeGetCurrentTime(TimeType_UserSystemClock, &now);
    TimeCalendarTime ct = {0}; TimeCalendarAdditionalInfo ci = {0};
    timeToCalendarTimeWithMyRule(now, &ct, &ci);
    out("time rc=0x%x year=%d ok=%d tz=%s\n", rc, ct.year, ct.year >= 2025 && ct.month >= 1 && ct.month <= 12, ci.timezoneName);
    // settings
    rc = setInitialize();
    u64 lc = 0; SetLanguage lang = -1;
    setGetSystemLanguage(&lc); setMakeLanguage(lc, &lang);
    out("settings rc=0x%x lang=%s id=%d\n", rc, (char*)&lc, lang);
    // applet state
    out("applet mode=%d focus=%d\n", appletGetOperationMode(), appletGetFocusState());
    // network: offline
    rc = nifmInitialize(NifmServiceType_User);
    NifmInternetConnectionType t; u32 st; NifmInternetConnectionStatus cs;
    out("nifm rc=0x%x online=%d\n", rc, R_SUCCEEDED(nifmGetInternetConnectionStatus(&t, &st, &cs)));
    // add-on content
    Service aocs; s32 aoc = -1;
    rc = smGetService(&aocs, "aoc:u");
    if (R_SUCCEEDED(rc)) { u64 pid = 0; serviceDispatchInOut(&aocs, 2, pid, aoc, .in_send_pid = true); serviceClose(&aocs); }
    out("aoc rc=0x%x count=%d\n", rc, aoc);
    // parental controls
    rc = pctlInitialize();
    bool restricted = true; pctlIsRestrictionEnabled(&restricted);
    out("pctl rc=0x%x restricted=%d\n", rc, restricted);
    // random
    csrngInitialize();
    u8 rnd[16] = {0}; csrngGetRandomBytes(rnd, sizeof rnd);
    int nz = 0; for (int i = 0; i < 16; i++) nz |= rnd[i];
    out("csrng nonzero=%d\n", nz != 0);
    // save data: write, commit, read back
    FsFileSystem save;
    rc = fsOpen_SaveData(&save, 0x0100000000001000ULL, uid);
    if (R_SUCCEEDED(rc)) {
        fsFsCreateFile(&save, "/progress.bin", 0, 0);
        FsFile f;
        if (R_SUCCEEDED(fsFsOpenFile(&save, "/progress.bin", FsOpenMode_Write | FsOpenMode_Append, &f))) {
            fsFileWrite(&f, 0, "level 7", 8, FsWriteOption_Flush); fsFileClose(&f);
        }
        fsFsCommit(&save);
        char buf[16] = {0}; u64 n = 0;
        if (R_SUCCEEDED(fsFsOpenFile(&save, "/progress.bin", FsOpenMode_Read, &f))) { fsFileRead(&f, 0, buf, 8, 0, &n); fsFileClose(&f); }
        out("save rc=0x%x read=%s\n", rc, buf);
        fsFsClose(&save);
    } else out("save rc=0x%x\n", rc);
    out("services done\n");
    return 0;
}
