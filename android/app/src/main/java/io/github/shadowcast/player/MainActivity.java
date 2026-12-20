package io.github.shadowcast.player;

import android.Manifest;
import android.app.NativeActivity;
import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.PackageManager;
import android.hardware.usb.UsbDevice;
import android.hardware.usb.UsbDeviceConnection;
import android.hardware.usb.UsbManager;
import android.os.Build;
import android.os.Bundle;
import android.util.Log;
import android.view.WindowManager;

/**
 * Thin shim over NativeActivity: obtains USB permission for the ShadowCast,
 * opens the device, and hands the file descriptor to Rust via JNI. The
 * UsbDeviceConnection (and therefore the fd) is owned HERE — Rust and libusb
 * never close it; it is closed only after nativeUsbDetached() on detach or
 * activity destruction.
 */
public class MainActivity extends NativeActivity {
    private static final String TAG = "shadowcast";
    private static final String ACTION_USB_PERMISSION =
            "io.github.shadowcast.player.USB_PERMISSION";

    // Known ShadowCast USB IDs: {vendorId, productId}.
    // Keep in sync with res/xml/device_filter.xml.
    private static final int[][] SHADOWCAST_IDS = {
            {0x345F, 0x2013}, // ShadowCast 2
            {0x32ED, 0x3701}, // ShadowCast 3
    };

    static {
        // NativeActivity dlopens the lib for android_main; load it here too
        // so JNI can resolve this class's native methods deterministically.
        System.loadLibrary("shadowcast_android");
    }

    private UsbManager usbManager;
    private UsbDeviceConnection connection;
    private UsbDevice openDevice;
    private BroadcastReceiver usbReceiver;
    private boolean permissionRequestPending;

    private static native void nativeUsbAttached(int fd, int vid, int pid);
    private static native void nativeUsbDetached();

    /**
     * Called from Rust over JNI (any thread). AndroidApp::set_window_flags
     * deadlocks against the winit event loop's RwLock, so Rust toggles
     * KEEP_SCREEN_ON here instead; posting to the UI thread keeps the caller
     * non-blocking.
     */
    void setKeepScreenOn(final boolean on) {
        runOnUiThread(() -> {
            if (on) {
                getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            } else {
                getWindow().clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            }
        });
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        usbManager = (UsbManager) getSystemService(Context.USB_SERVICE);

        usbReceiver = new BroadcastReceiver() {
            @Override
            public void onReceive(Context context, Intent intent) {
                String action = intent.getAction();
                UsbDevice device = intent.getParcelableExtra(UsbManager.EXTRA_DEVICE);
                if (ACTION_USB_PERMISSION.equals(action)) {
                    // Clear on both grant and deny so a denied user gets
                    // re-prompted on the next resume/replug.
                    permissionRequestPending = false;
                    if (intent.getBooleanExtra(UsbManager.EXTRA_PERMISSION_GRANTED, false)
                            && device != null) {
                        openShadowcast(device);
                    } else {
                        Log.w(TAG, "USB permission denied");
                    }
                } else if (UsbManager.ACTION_USB_DEVICE_DETACHED.equals(action)) {
                    if (device != null && openDevice != null
                            && device.getDeviceId() == openDevice.getDeviceId()) {
                        closeShadowcast();
                    }
                } else if (UsbManager.ACTION_USB_DEVICE_ATTACHED.equals(action)) {
                    if (device != null && isShadowcast(device)) {
                        requestOrOpen(device);
                    }
                }
            }
        };
        IntentFilter filter = new IntentFilter();
        filter.addAction(ACTION_USB_PERMISSION);
        filter.addAction(UsbManager.ACTION_USB_DEVICE_ATTACHED);
        filter.addAction(UsbManager.ACTION_USB_DEVICE_DETACHED);
        // RECEIVER_NOT_EXPORTED is required for the custom action on API 33+;
        // the flags overload exists since API 26 but pre-33 frameworks ignore
        // the bit, so branch explicitly rather than rely on that leniency.
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            registerReceiver(usbReceiver, filter, Context.RECEIVER_NOT_EXPORTED);
        } else {
            registerReceiver(usbReceiver, filter);
        }

        // Android treats UVC (video-class) USB devices as cameras: without
        // CAMERA the UsbUserPermissionManager refuses the device grant.
        // RECORD_AUDIO covers the capture card's mic route (audio phase).
        java.util.ArrayList<String> missing = new java.util.ArrayList<>();
        for (String p : new String[] {Manifest.permission.CAMERA, Manifest.permission.RECORD_AUDIO}) {
            if (checkSelfPermission(p) != PackageManager.PERMISSION_GRANTED) {
                missing.add(p);
            }
        }
        if (!missing.isEmpty()) {
            requestPermissions(missing.toArray(new String[0]), 1);
        }

        handleIntentOrScan(getIntent());
    }

    @Override
    public void onRequestPermissionsResult(int requestCode, String[] permissions, int[] grantResults) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults);
        // CAMERA gates the USB device grant for UVC devices — retry the scan
        // now that the user has answered.
        if (connection == null) {
            scanForShadowcast();
        }
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        // singleTask: USB_DEVICE_ATTACHED launches land here when the
        // activity already exists.
        handleIntentOrScan(intent);
    }

    @Override
    protected void onStart() {
        super.onStart();
        if (connection == null) {
            scanForShadowcast();
        }
    }

    @Override
    protected void onStop() {
        super.onStop();
        // Close the USB connection while backgrounded: Rust has already torn
        // down its capture source (winit suspended()), and re-wrapping a fd
        // whose interfaces were released proved flaky (~25s of retry churn).
        // A fresh UsbDeviceConnection on onStart makes resume deterministic.
        // Permission persists, so no dialog re-appears.
        closeShadowcast();
    }

    @Override
    protected void onResume() {
        super.onResume();
        if (connection == null) {
            scanForShadowcast();
        }
    }

    @Override
    protected void onDestroy() {
        closeShadowcast();
        if (usbReceiver != null) {
            unregisterReceiver(usbReceiver);
            usbReceiver = null;
        }
        super.onDestroy();
        if (isFinishing()) {
            // winit's event loop cannot be re-created in the same process; a
            // relaunch into a cached process shows a stuck splash. Exit so
            // the next launch gets a fresh process (standard NativeActivity+
            // winit practice).
            System.exit(0);
        }
    }

    private void handleIntentOrScan(Intent intent) {
        UsbDevice device = intent != null
                ? (UsbDevice) intent.getParcelableExtra(UsbManager.EXTRA_DEVICE)
                : null;
        if (device != null && isShadowcast(device)) {
            // Launched via USB_DEVICE_ATTACHED: permission is implicitly
            // granted for this device.
            openShadowcast(device);
        } else {
            scanForShadowcast();
        }
    }

    private void scanForShadowcast() {
        for (UsbDevice device : usbManager.getDeviceList().values()) {
            if (isShadowcast(device)) {
                requestOrOpen(device);
                return;
            }
        }
    }

    private void requestOrOpen(UsbDevice device) {
        if (usbManager.hasPermission(device)) {
            openShadowcast(device);
        } else if (!permissionRequestPending) {
            permissionRequestPending = true;
            PendingIntent pi = PendingIntent.getBroadcast(
                    this,
                    0,
                    new Intent(ACTION_USB_PERMISSION).setPackage(getPackageName()),
                    PendingIntent.FLAG_MUTABLE);
            usbManager.requestPermission(device, pi);
        }
    }

    private boolean isShadowcast(UsbDevice device) {
        for (int[] id : SHADOWCAST_IDS) {
            if (device.getVendorId() == id[0] && device.getProductId() == id[1]) {
                return true;
            }
        }
        return false;
    }

    private void openShadowcast(UsbDevice device) {
        if (connection != null) {
            return; // already connected
        }
        UsbDeviceConnection conn = usbManager.openDevice(device);
        if (conn == null) {
            Log.e(TAG, "openDevice failed for " + device.getDeviceName());
            return;
        }
        connection = conn;
        openDevice = device;
        Log.i(TAG, "ShadowCast opened: vid=0x" + Integer.toHexString(device.getVendorId())
                + " pid=0x" + Integer.toHexString(device.getProductId())
                + " fd=" + conn.getFileDescriptor());
        nativeUsbAttached(conn.getFileDescriptor(), device.getVendorId(),
                device.getProductId());
    }

    private void closeShadowcast() {
        if (connection == null) {
            return;
        }
        // Clear the Rust registry first; the in-flight UvcSource notices the
        // dead transfers and the app's disconnect/reconnect logic tears it
        // down. Only then is the fd actually closed.
        nativeUsbDetached();
        connection.close();
        connection = null;
        openDevice = null;
        Log.i(TAG, "ShadowCast closed");
    }
}
