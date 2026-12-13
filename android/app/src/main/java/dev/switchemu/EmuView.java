package dev.switchemu;

import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.Rect;
import android.view.MotionEvent;
import android.view.View;

/** Shows emulator frames, the guest log, and on-screen controller buttons. */
public class EmuView extends View {
    private static final int W = 1280, H = 720;
    // HidNpadButton bits
    private static final long A = 1, B = 2, X = 4, Y = 8, L = 1 << 6, R = 1 << 7, ZL = 1 << 8, ZR = 1 << 9,
        PLUS = 1 << 10, MINUS = 1 << 11, LEFT = 1 << 12, UP = 1 << 13, RIGHT = 1 << 14, DOWN = 1 << 15;

    private static final class Btn {
        final String label; final long bit; float cx, cy, r;
        Btn(String label, long bit) { this.label = label; this.bit = bit; }
    }
    private final Btn[] btns = {
        new Btn("A", A), new Btn("B", B), new Btn("X", X), new Btn("Y", Y),
        new Btn("◀", LEFT), new Btn("▲", UP), new Btn("▶", RIGHT), new Btn("▼", DOWN),
        new Btn("L", L), new Btn("R", R), new Btn("ZL", ZL), new Btn("ZR", ZR),
        new Btn("−", MINUS), new Btn("+", PLUS),
    };
    private final int[] pixels = new int[W * H];
    private final Bitmap bmp = Bitmap.createBitmap(W, H, Bitmap.Config.ARGB_8888);
    private final Paint btnPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint textPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint logPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Rect dst = new Rect();
    private long seen = 0, pressed = 0;

    public EmuView(Context c) {
        super(c);
        setBackgroundColor(Color.BLACK);
        textPaint.setColor(Color.WHITE);
        textPaint.setTextAlign(Paint.Align.CENTER);
        logPaint.setColor(0xFF7CFC00);
        logPaint.setTypeface(android.graphics.Typeface.MONOSPACE);
        postOnAnimation(this::tick);
    }

    private void tick() {
        long f = Native.getFrame(pixels, seen);
        if (f > seen) {
            seen = f;
            bmp.setPixels(pixels, 0, W, 0, 0, W, H);
        }
        invalidate();
        postOnAnimation(this::tick);
    }

    @Override
    protected void onSizeChanged(int w, int h, int ow, int oh) {
        float u = Math.min(w, h) / 9f; // button unit
        float r = u * 0.55f;
        place(0, w - 1.2f * u, h - 3.0f * u, r);  // A right
        place(1, w - 2.4f * u, h - 1.8f * u, r);  // B bottom
        place(2, w - 2.4f * u, h - 4.2f * u, r);  // X top
        place(3, w - 3.6f * u, h - 3.0f * u, r);  // Y left
        place(4, 1.2f * u, h - 3.0f * u, r);
        place(5, 2.4f * u, h - 4.2f * u, r);
        place(6, 3.6f * u, h - 3.0f * u, r);
        place(7, 2.4f * u, h - 1.8f * u, r);
        place(8, 1.3f * u, 1.0f * u, r);
        place(9, w - 1.3f * u, 1.0f * u, r);
        place(10, 2.7f * u, 1.0f * u, r);
        place(11, w - 2.7f * u, 1.0f * u, r);
        place(12, w / 2f - 1.0f * u, h - 0.8f * u, r * 0.7f);
        place(13, w / 2f + 1.0f * u, h - 0.8f * u, r * 0.7f);
        textPaint.setTextSize(r * 0.9f);
        logPaint.setTextSize(Math.max(12f, h / 45f));
        // 16:9 picture, centered
        int pw = w, ph = w * H / W;
        if (ph > h) { ph = h; pw = h * W / H; }
        dst.set((w - pw) / 2, (h - ph) / 2, (w + pw) / 2, (h + ph) / 2);
    }

    private void place(int i, float x, float y, float r) { btns[i].cx = x; btns[i].cy = y; btns[i].r = r; }

    @Override
    protected void onDraw(Canvas c) {
        if (seen > 0) c.drawBitmap(bmp, null, dst, null);
        else drawLog(c);
        for (Btn b : btns) {
            btnPaint.setColor((pressed & b.bit) != 0 ? 0x99FFFFFF : 0x44FFFFFF);
            c.drawCircle(b.cx, b.cy, b.r, btnPaint);
            c.drawText(b.label, b.cx, b.cy + textPaint.getTextSize() / 3, textPaint);
        }
    }

    private void drawLog(Canvas c) {
        String[] lines = Native.getLog().split("\n");
        float lh = logPaint.getTextSize() * 1.2f;
        int max = (int) (getHeight() / lh) - 1;
        int from = Math.max(0, lines.length - max);
        for (int i = from; i < lines.length; i++) c.drawText(lines[i], 16, lh * (i - from + 1), logPaint);
    }

    @Override
    public boolean onTouchEvent(MotionEvent e) {
        int action = e.getActionMasked();
        int up = (action == MotionEvent.ACTION_POINTER_UP) ? e.getActionIndex() : -1;
        long now = 0;
        if (action != MotionEvent.ACTION_UP && action != MotionEvent.ACTION_CANCEL) {
            for (int p = 0; p < e.getPointerCount(); p++) {
                if (p == up) continue;
                float x = e.getX(p), y = e.getY(p);
                for (Btn b : btns) {
                    float dx = x - b.cx, dy = y - b.cy, hit = b.r * 1.25f;
                    if (dx * dx + dy * dy <= hit * hit) now |= b.bit;
                }
            }
        }
        pressed = now;
        Native.setButtons(now);
        return true;
    }
}
