package org.teleportviewer;

import android.app.Activity;
import android.graphics.Bitmap;
import android.os.Bundle;
import android.view.View;
import android.view.WindowManager;
import android.widget.ImageView;
import android.widget.TextView;
import android.widget.Toast;

import java.util.concurrent.atomic.AtomicReference;

/** Full-screen video (and audio) playback for one selected source. */
public final class ViewerActivity extends Activity implements TeleportClient.Listener {
    public static final String EXTRA_NAME = "org.teleportviewer.NAME";
    public static final String EXTRA_HOST = "org.teleportviewer.HOST";
    public static final String EXTRA_PORT = "org.teleportviewer.PORT";

    private final AtomicReference<Bitmap> pendingFrame = new AtomicReference<>();

    private ImageView video;
    private TextView status;
    private TeleportClient client;
    private String host;
    private int port;
    private volatile boolean frameScheduled;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.activity_viewer);

        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);

        video = (ImageView) findViewById(R.id.video);
        status = (TextView) findViewById(R.id.viewer_status);

        String name = getIntent().getStringExtra(EXTRA_NAME);
        host = getIntent().getStringExtra(EXTRA_HOST);
        port = getIntent().getIntExtra(EXTRA_PORT, 0);

        if (host == null || host.isEmpty() || port <= 0 || port > 65535) {
            Toast.makeText(this, "Invalid source address", Toast.LENGTH_LONG).show();
            finish();
            return;
        }

        if (name == null || name.isEmpty()) {
            name = host;
        }

        TextView source = (TextView) findViewById(R.id.source);
        source.setText(name + "   " + host + ":" + port);
        setTitle(name);

        hideSystemUi();
    }

    @Override
    protected void onStart() {
        super.onStart();
        hideSystemUi();
        status.setText("Connecting to " + host + ":" + port + "...");

        client = new TeleportClient(getApplicationContext(), Settings.lowLatency(this));
        client.start(host, port, this);
    }

    @Override
    protected void onStop() {
        if (client != null) {
            client.stop();
            client = null;
        }
        super.onStop();
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        if (hasFocus) {
            hideSystemUi();
        }
    }

    @Override
    public void onVideo(Bitmap frame) {
        if (isFinishing() || isDestroyed()) {
            frame.recycle();
            return;
        }

        Bitmap previous = pendingFrame.getAndSet(frame);
        if (previous != null && previous != frame) {
            previous.recycle();
        }
        scheduleFrame();
    }

    @Override
    public void onStatus(String text) {
        runOnUiThread(new Runnable() {
            @Override
            public void run() {
                if (!isFinishing() && !isDestroyed()) {
                    status.setText(text);
                }
            }
        });
    }

    private void scheduleFrame() {
        if (frameScheduled) {
            return;
        }
        frameScheduled = true;

        video.post(new Runnable() {
            @Override
            public void run() {
                frameScheduled = false;
                Bitmap frame = pendingFrame.getAndSet(null);
                if (frame != null && !isFinishing() && !isDestroyed()) {
                    video.setImageBitmap(frame);
                }
            }
        });
    }

    private void hideSystemUi() {
        getWindow().getDecorView().setSystemUiVisibility(
                View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                        | View.SYSTEM_UI_FLAG_FULLSCREEN
                        | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                        | View.SYSTEM_UI_FLAG_LAYOUT_STABLE
                        | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                        | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION);
    }
}
