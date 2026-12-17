package org.example.simboxprobe;

import android.app.Activity;
import android.graphics.Canvas;
import android.graphics.Paint;
import android.os.Bundle;
import android.view.View;
import java.io.IOException;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;

public final class Probe extends Activity {
    @Override public void onCreate(Bundle state) {
        super.onCreate(state);
        if (android.os.Build.VERSION.SDK_INT >= 30) getWindow().setDecorFitsSystemWindows(false);
        final String revision;
        try (InputStream stream = getAssets().open("revision")) {
            byte[] data = new byte[65];
            int size = stream.read(data);
            revision = new String(data, 0, size, StandardCharsets.US_ASCII);
            if (!revision.matches("[0-9a-f]{40}([0-9a-f]{24})?")) throw new IOException();
        } catch (IOException e) {
            throw new IllegalStateException("Missing build revision", e);
        }
        View probe = new View(this) {
            final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);
            @Override protected void onDraw(Canvas canvas) {
                float w = getWidth(), h = getHeight();
                canvas.drawColor(0xff112233);
                paint.setColor(0xffffffff);
                paint.setTextAlign(Paint.Align.CENTER);
                paint.setTextSize(w / 16);
                canvas.drawText("Simbox Probe", w / 2, h * .30f, paint);
                canvas.drawText(revision.substring(0, 12), w / 2, h * .75f, paint);
                for (int i = 0; i < revision.length(); i++) {
                    int digit = Character.digit(revision.charAt(i), 16);
                    for (int j = 0; j < 4; j++) {
                        paint.setColor((digit & (8 >> j)) == 0 ? 0xffff0000 : 0xff0000ff);
                        canvas.drawRect(i * w / revision.length(), h * (.4f + j * .05f),
                            (i + 1) * w / revision.length(), h * (.45f + j * .05f), paint);
                    }
                }
            }
        };
        probe.setContentDescription("Simbox Probe revision " + revision);
        probe.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_YES);
        setContentView(probe);
    }
}
