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
    private static final int PICK = 1;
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
        open.setText("Open .nro (fast, native)");
        open.setOnClickListener(v -> { nce = true; pick(); });
        openSafe = new Button(this);
        openSafe.setText("Open .nro (safe, interpreter)");
        openSafe.setOnClickListener(v -> { nce = false; pick(); });
        menu.addView(open);
        menu.addView(openSafe);
        root.addView(menu, new FrameLayout.LayoutParams(
            FrameLayout.LayoutParams.WRAP_CONTENT, FrameLayout.LayoutParams.WRAP_CONTENT, Gravity.CENTER));
        setContentView(root);
        getWindow().getDecorView().setSystemUiVisibility(
            View.SYSTEM_UI_FLAG_FULLSCREEN | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION | View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY);
        menu.setVisibility(Native.isRunning() ? View.GONE : View.VISIBLE);
    }

    private void pick() {
        Intent i = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        i.addCategory(Intent.CATEGORY_OPENABLE);
        i.setType("*/*");
        startActivityForResult(i, PICK);
    }

    @Override
    protected void onActivityResult(int req, int res, Intent data) {
        super.onActivityResult(req, res, data);
        if (req != PICK || res != RESULT_OK || data == null) return;
        try {
            Uri uri = data.getData();
            String name = "app.nro";
            try (Cursor c = getContentResolver().query(uri, null, null, null, null)) {
                if (c != null && c.moveToFirst()) {
                    int idx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME);
                    if (idx >= 0) name = c.getString(idx);
                }
            }
            File dst = new File(getFilesDir(), name.replace('/', '_'));
            try (InputStream in = getContentResolver().openInputStream(uri);
                 FileOutputStream out = new FileOutputStream(dst)) {
                byte[] buf = new byte[1 << 16];
                int n;
                while ((n = in.read(buf)) > 0) out.write(buf, 0, n);
            }
            File sdmc = getExternalFilesDir("sdmc");
            if (sdmc == null) sdmc = new File(getFilesDir(), "sdmc");
            if (Native.start(dst.getAbsolutePath(), sdmc.getAbsolutePath(), nce)) {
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
