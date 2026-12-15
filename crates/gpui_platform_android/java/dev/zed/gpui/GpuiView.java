package dev.zed.gpui;

import android.content.Context;
import android.view.Choreographer;
import android.view.MotionEvent;
import android.view.Surface;
import android.view.SurfaceHolder;
import android.view.SurfaceView;

/**
 * The surface GPUI draws into. Forwards surface lifecycle, vsync frames and touches
 * to the native library over JNI. All calls happen on the main thread.
 *
 * <p>The GPUI application and its window live as long as the process: when an
 * activity finishes (Back) and a new one starts, its view attaches a new surface to
 * the same window.
 */
public final class GpuiView extends SurfaceView implements SurfaceHolder.Callback, Choreographer.FrameCallback {
    private static final int TOUCH_STARTED = 0;
    private static final int TOUCH_MOVED = 1;
    private static final int TOUCH_ENDED = 2;
    private static final int TOUCH_CANCELLED = 3;

    /** Main thread only. Lets the native side tell views apart; see nativeSurfaceDestroyed. */
    private static int nextViewId;

    private final int viewId = ++nextViewId;
    private boolean framesRunning;

    public GpuiView(Context context) {
        super(context);
        getHolder().addCallback(this);
        setFocusable(true);
        setFocusableInTouchMode(true);
        nativeInit(density());
    }

    private float density() {
        return getResources().getDisplayMetrics().density;
    }

    @Override
    public void surfaceCreated(SurfaceHolder holder) {}

    @Override
    public void surfaceChanged(SurfaceHolder holder, int format, int width, int height) {
        nativeSurfaceChanged(holder.getSurface(), density(), viewId);
        if (!framesRunning) {
            framesRunning = true;
            Choreographer.getInstance().postFrameCallback(this);
        }
    }

    @Override
    public void surfaceDestroyed(SurfaceHolder holder) {
        framesRunning = false;
        Choreographer.getInstance().removeFrameCallback(this);
        nativeSurfaceDestroyed(viewId);
    }

    @Override
    public void doFrame(long frameTimeNanos) {
        if (!framesRunning) {
            return;
        }
        nativeFrame(frameTimeNanos, viewId);
        Choreographer.getInstance().postFrameCallback(this);
    }

    @Override
    public boolean onTouchEvent(MotionEvent event) {
        switch (event.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
            case MotionEvent.ACTION_POINTER_DOWN:
                sendPointer(event, event.getActionIndex(), TOUCH_STARTED);
                break;
            case MotionEvent.ACTION_MOVE:
                for (int i = 0; i < event.getPointerCount(); i++) {
                    sendPointer(event, i, TOUCH_MOVED);
                }
                break;
            case MotionEvent.ACTION_UP:
            case MotionEvent.ACTION_POINTER_UP:
                sendPointer(event, event.getActionIndex(), TOUCH_ENDED);
                break;
            case MotionEvent.ACTION_CANCEL:
                for (int i = 0; i < event.getPointerCount(); i++) {
                    sendPointer(event, i, TOUCH_CANCELLED);
                }
                break;
            default:
                return super.onTouchEvent(event);
        }
        return true;
    }

    private void sendPointer(MotionEvent event, int index, int phase) {
        nativeTouch(phase, event.getPointerId(index), event.getX(index), event.getY(index), viewId);
    }

    private native void nativeInit(float density);

    private native void nativeSurfaceChanged(Surface surface, float density, int viewId);

    /**
     * Android may report this view's surface destroyed after another view's surface is
     * already live (a second activity starts before this one stops). The native side
     * ignores it unless this view still owns the window.
     */
    private native void nativeSurfaceDestroyed(int viewId);

    /**
     * Frames and touches carry the view id too: while two views are alive, only the one
     * whose surface the window draws into drives it.
     */
    private native void nativeFrame(long frameTimeNanos, int viewId);

    private native void nativeTouch(int phase, int pointerId, float x, float y, int viewId);
}
