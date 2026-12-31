import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.PorterDuff;
import android.graphics.PorterDuffXfermode;
import android.graphics.drawable.AdaptiveIconDrawable;
import android.graphics.drawable.Drawable;
import android.os.Looper;
import java.io.FileDescriptor;
import java.io.FileOutputStream;

/** 폰에서 app_process로 잠깐 실행해 앱 아이콘을 맥 모양의 PNG로 표준 출력에 쓴다. 설치하지 않는다. */
public final class AppIcon {
    private static final int SIZE = 1024;
    /** 맥 아이콘 규격: 1024 안에 824 크기의 둥근 사각형. */
    private static final int EDGE = 100;
    private static final float RADIUS = 185f;

    public static void main(String[] args) throws Exception {
        Looper.prepareMainLooper();
        Class<?> type = Class.forName("android.app.ActivityThread");
        Object thread = type.getMethod("systemMain").invoke(null);
        Context context = (Context) type.getMethod("getSystemContext").invoke(thread);
        Drawable icon = context.getPackageManager().getApplicationIcon(args[0]);

        Bitmap art = Bitmap.createBitmap(SIZE, SIZE, Bitmap.Config.ARGB_8888);
        Canvas canvas = new Canvas(art);
        canvas.drawColor(Color.WHITE);
        if (icon instanceof AdaptiveIconDrawable) {
            // 층은 보이는 부분보다 사방으로 25%씩 크다. 폰의 마스크 없이 직접 그린다.
            AdaptiveIconDrawable adaptive = (AdaptiveIconDrawable) icon;
            int margin = EDGE - (SIZE - 2 * EDGE) / 4;
            draw(adaptive.getBackground(), canvas, margin);
            draw(adaptive.getForeground(), canvas, margin);
        } else {
            draw(icon, canvas, EDGE);
        }

        Bitmap out = Bitmap.createBitmap(SIZE, SIZE, Bitmap.Config.ARGB_8888);
        canvas = new Canvas(out);
        Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);
        canvas.drawRoundRect(EDGE, EDGE, SIZE - EDGE, SIZE - EDGE, RADIUS, RADIUS, paint);
        paint.setXfermode(new PorterDuffXfermode(PorterDuff.Mode.SRC_IN));
        canvas.drawBitmap(art, 0, 0, paint);
        try (FileOutputStream stream = new FileOutputStream(FileDescriptor.out)) {
            out.compress(Bitmap.CompressFormat.PNG, 100, stream);
        }
        System.exit(0);
    }

    private static void draw(Drawable d, Canvas canvas, int margin) {
        if (d == null) return;
        d.setBounds(margin, margin, SIZE - margin, SIZE - margin);
        d.draw(canvas);
    }
}
