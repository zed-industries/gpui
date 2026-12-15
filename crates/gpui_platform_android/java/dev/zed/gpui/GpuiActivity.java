package dev.zed.gpui;

import android.app.Activity;
import android.content.pm.ActivityInfo;
import android.content.pm.PackageManager;
import android.os.Bundle;

/**
 * Hosts a GPUI application. Loads the native library named by the activity's
 * {@code dev.zed.gpui.lib_name} meta-data; its {@code JNI_OnLoad} registers the
 * native methods the host calls.
 */
public class GpuiActivity extends Activity {
    public static final String LIB_NAME_KEY = "dev.zed.gpui.lib_name";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        System.loadLibrary(nativeLibraryName());
        setContentView(new GpuiView(this));
    }

    private String nativeLibraryName() {
        ActivityInfo info;
        try {
            info = getPackageManager().getActivityInfo(getComponentName(), PackageManager.GET_META_DATA);
        } catch (PackageManager.NameNotFoundException e) {
            throw new IllegalStateException("Cannot read meta-data for " + getComponentName(), e);
        }
        String name = info.metaData == null ? null : info.metaData.getString(LIB_NAME_KEY);
        if (name == null) {
            throw new IllegalStateException(
                getComponentName() + " is missing <meta-data android:name=\"" + LIB_NAME_KEY + "\">");
        }
        return name;
    }
}
