package dev.switchemu;

import android.app.Activity;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;
import android.provider.OpenableColumns;
import android.view.Gravity;
import android.view.View;
import android.widget.Button;
import android.widget.FrameLayout;
import android.widget.Toast;
import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;

public class MainActivity extends Activity {
    private static final int PICK = 1, PICK_KEYS = 2, PICK_ZIP = 3;
    private android.os.ParcelFileDescriptor gameFd; // kept open while a big game file is read in place
    private EmuView view;
    private Button open, openSafe;
    private android.widget.LinearLayout menu;
    private boolean nce = true;

    @Override
    protected void onCreate(Bundle b) {
        super.onCreate(b);
        FrameLayout root = new FrameLayout(this);
        view = new EmuView(this);
        root.addView(view);
        menu = new android.widget.LinearLayout(this);
        menu.setOrientation(android.widget.LinearLayout.VERTICAL);
        open = new Button(this);
        open.setText("Open game: .nro .nso .nsp (fast, native)");
        open.setOnClickListener(v -> { nce = true; pick(); });
        openSafe = new Button(this);
        openSafe.setText("Open game (safe, interpreter)");
        openSafe.setOnClickListener(v -> { nce = false; pick(); });
        Button keys = new Button(this);
        keys.setText("Import prod.keys / title.keys (from your console)");
        keys.setOnClickListener(v -> pick(PICK_KEYS));
        menu.addView(open);
        menu.addView(openSafe);
        menu.addView(keys);
        Button zip = new Button(this);
        zip.setText("Import game data (.zip) to SD");
        zip.setOnClickListener(v -> pick(PICK_ZIP));
        menu.addView(zip);
        root.addView(menu, new FrameLayout.LayoutParams(
            FrameLayout.LayoutParams.WRAP_CONTENT, FrameLayout.LayoutParams.WRAP_CONTENT, Gravity.CENTER));
        setContentView(root);
        getWindow().getDecorView().setSystemUiVisibility(
            View.SYSTEM_UI_FLAG_FULLSCREEN | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION | View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY);
        menu.setVisibility(Native.isRunning() ? View.GONE : View.VISIBLE);
    }

    private void pick() { pick(PICK); }

    private void pick(int code) {
        Intent i = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        i.addCategory(Intent.CATEGORY_OPENABLE);
        i.setType("*/*");
        startActivityForResult(i, code);
    }

    private File sdmcDir() {
        File sdmc = getExternalFilesDir("sdmc");
        if (sdmc == null) sdmc = new File(getFilesDir(), "sdmc");
        sdmc.mkdirs();
        return sdmc;
    }

    private void copy(Uri uri, File dst) throws java.io.IOException {
        try (InputStream in = getContentResolver().openInputStream(uri);
             FileOutputStream out = new FileOutputStream(dst)) {
            byte[] buf = new byte[1 << 16];
            int n;
            while ((n = in.read(buf)) > 0) out.write(buf, 0, n);
        }
    }

    @Override
    protected void onActivityResult(int req, int res, Intent data) {
        super.onActivityResult(req, res, data);
        if ((req != PICK && req != PICK_KEYS && req != PICK_ZIP) || res != RESULT_OK || data == null) return;
        try {
            Uri uri = data.getData();
            String name = "app.nro";
            long size = -1;
            try (Cursor c = getContentResolver().query(uri, null, null, null, null)) {
                if (c != null && c.moveToFirst()) {
                    int idx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME);
                    if (idx >= 0) name = c.getString(idx);
                    int sidx = c.getColumnIndex(OpenableColumns.SIZE);
                    if (sidx >= 0 && !c.isNull(sidx)) size = c.getLong(sidx);
                }
            }
            File sdmc = sdmcDir();
            if (req == PICK_ZIP) {
                // unpack into the emulated SD card keeping the archive's folders (e.g. switch/<game>/...)
                int n = 0;
                try (java.util.zip.ZipInputStream z = new java.util.zip.ZipInputStream(getContentResolver().openInputStream(uri))) {
                    String root = sdmc.getCanonicalPath() + File.separator;
                    byte[] buf = new byte[1 << 16];
                    for (java.util.zip.ZipEntry e; (e = z.getNextEntry()) != null; ) {
                        File f = new File(sdmc, e.getName());
                        if (!f.getCanonicalPath().startsWith(root)) continue; // no ../ escapes
                        if (e.isDirectory()) { f.mkdirs(); continue; }
                        f.getParentFile().mkdirs();
                        try (java.io.FileOutputStream o = new java.io.FileOutputStream(f)) {
                            for (int r; (r = z.read(buf)) > 0; ) o.write(buf, 0, r);
                        }
                        n++;
                    }
                }
                Toast.makeText(this, "imported " + n + " files to SD", Toast.LENGTH_LONG).show();
                return;
            }
            if (req == PICK_KEYS) {
                String target = name.toLowerCase().contains("title") ? "title.keys" : "prod.keys";
                copy(uri, new File(sdmc, target));
                Toast.makeText(this, "imported " + target, Toast.LENGTH_SHORT).show();
                return;
            }
            String path;
            boolean nro = name.toLowerCase().endsWith(".nro");
            if (!nro && size > 64L * 1024 * 1024) {
                // big game files are read in place through the file descriptor
                gameFd = getContentResolver().openFileDescriptor(uri, "r");
                path = "/proc/self/fd/" + gameFd.getFd();
            } else {
                File dst = new File(getFilesDir(), name.replace('/', '_'));
                copy(uri, dst);
                path = dst.getAbsolutePath();
            }
            if (Native.start(path, sdmc.getAbsolutePath(), nce)) {
                menu.setVisibility(View.GONE);
            } else {
                Toast.makeText(this, "emulator already running", Toast.LENGTH_SHORT).show();
            }
        } catch (Exception e) {
            Toast.makeText(this, "open failed: " + e, Toast.LENGTH_LONG).show();
        }
    }

    @Override
    protected void onDestroy() {
        if (isFinishing()) Native.stop();
        super.onDestroy();
    }
}
