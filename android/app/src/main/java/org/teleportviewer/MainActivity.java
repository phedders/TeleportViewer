package org.teleportviewer;

import android.app.Activity;
import android.app.AlertDialog;
import android.content.Context;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.text.InputType;
import android.view.LayoutInflater;
import android.view.View;
import android.view.ViewGroup;
import android.view.WindowInsets;
import android.widget.AdapterView;
import android.widget.ArrayAdapter;
import android.widget.Button;
import android.widget.CheckBox;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.ListView;
import android.widget.TextView;
import android.widget.Toast;

import java.util.ArrayList;
import java.util.List;
import java.util.Locale;

/** The launcher screen: a live menu of discovered Teleport sources. */
public final class MainActivity extends Activity implements TeleportDiscovery.Listener {
    private final ArrayList<TeleportDiscovery.Source> items = new ArrayList<>();

    private TeleportDiscovery discovery;
    private SourceAdapter adapter;
    private ListView list;
    private TextView status;
    private boolean discoveryError;
    private boolean sourceFocusApplied;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.activity_main);
        applyWindowInsets();

        status = (TextView) findViewById(R.id.status);
        list = (ListView) findViewById(R.id.sources);
        adapter = new SourceAdapter(this, items);
        list.setAdapter(adapter);
        list.requestFocus();
        list.setOnItemClickListener(new AdapterView.OnItemClickListener() {
            @Override
            public void onItemClick(
                    AdapterView<?> parent, View view, int position, long id) {
                if (position >= 0 && position < items.size()) {
                    open(items.get(position));
                }
            }
        });

        CheckBox lowLatency = (CheckBox) findViewById(R.id.low_latency);
        lowLatency.setChecked(Settings.lowLatency(this));
        lowLatency.setOnCheckedChangeListener(
                (buttonView, isChecked) -> Settings.setLowLatency(this, isChecked));

        Button refresh = (Button) findViewById(R.id.refresh);
        refresh.setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View view) {
                discoveryError = false;
                status.setText(R.string.searching);
                discovery.restart();
            }
        });

        Button manual = (Button) findViewById(R.id.manual);
        manual.setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View view) {
                showManualDialog();
            }
        });

        discovery = new TeleportDiscovery(this, this);
        handleIntent(getIntent());
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        handleIntent(intent);
    }

    @SuppressWarnings("deprecation")
    private void applyWindowInsets() {
        final View root = findViewById(R.id.root);
        final int base = Math.round(20 * getResources().getDisplayMetrics().density);

        root.setOnApplyWindowInsetsListener(new View.OnApplyWindowInsetsListener() {
            @Override
            public WindowInsets onApplyWindowInsets(View view, WindowInsets insets) {
                view.setPadding(
                        base + insets.getSystemWindowInsetLeft(),
                        base + insets.getSystemWindowInsetTop(),
                        base + insets.getSystemWindowInsetRight(),
                        base + insets.getSystemWindowInsetBottom());
                return insets;
            }
        });
        root.requestApplyInsets();
    }

    @Override
    protected void onStart() {
        super.onStart();
        discovery.start();
    }

    @Override
    protected void onStop() {
        discovery.stop();
        super.onStop();
    }

    @Override
    public void onSources(List<TeleportDiscovery.Source> sources) {
        if (isFinishing() || isDestroyed()) {
            return;
        }

        items.clear();
        items.addAll(sources);
        adapter.notifyDataSetChanged();

        if (!sources.isEmpty()) {
            if (!sourceFocusApplied) {
                sourceFocusApplied = true;
                list.requestFocus();
                list.setSelection(0);
            } else if (list.hasFocus()) {
                list.setSelection(0);
            }
        }

        if (!sources.isEmpty()) {
            status.setText(String.format(
                    Locale.US,
                    "%d source%s found - tap to view",
                    sources.size(),
                    sources.size() == 1 ? "" : "s"));
        } else if (!discoveryError) {
            status.setText(R.string.searching);
        }
    }

    @Override
    public void onError(String message) {
        if (isFinishing() || isDestroyed()) {
            return;
        }
        discoveryError = true;
        status.setText(message);
    }

    private void open(TeleportDiscovery.Source source) {
        open(source.name, source.host, source.port);
    }

    private void open(String name, String host, int port) {
        Intent intent = new Intent(this, ViewerActivity.class);
        intent.putExtra(ViewerActivity.EXTRA_NAME, name);
        intent.putExtra(ViewerActivity.EXTRA_HOST, host);
        intent.putExtra(ViewerActivity.EXTRA_PORT, port);
        startActivity(intent);
    }

    private void showManualDialog() {
        float density = getResources().getDisplayMetrics().density;
        int padding = Math.round(20 * density);

        LinearLayout layout = new LinearLayout(this);
        layout.setOrientation(LinearLayout.VERTICAL);
        layout.setPadding(padding, Math.round(8 * density), padding, 0);

        final EditText hostInput = new EditText(this);
        hostInput.setHint(R.string.manual_host_hint);
        hostInput.setSingleLine(true);

        final EditText portInput = new EditText(this);
        portInput.setHint(R.string.manual_port_hint);
        portInput.setInputType(InputType.TYPE_CLASS_NUMBER);
        portInput.setSingleLine(true);
        portInput.setText("9998");

        layout.addView(hostInput);
        layout.addView(portInput);

        new AlertDialog.Builder(this)
                .setTitle(R.string.manual_connect)
                .setView(layout)
                .setPositiveButton(R.string.watch, (dialog, which) -> {
                    String host = hostInput.getText().toString().trim();
                    int port;
                    try {
                        port = Integer.parseInt(portInput.getText().toString().trim());
                    } catch (NumberFormatException e) {
                        port = -1;
                    }

                    if (host.isEmpty() || port <= 0 || port > 65535) {
                        Toast.makeText(
                                MainActivity.this,
                                R.string.invalid_address,
                                Toast.LENGTH_LONG).show();
                        return;
                    }

                    open(host, host, port);
                })
                .setNegativeButton(R.string.cancel, null)
                .show();
    }

    private void handleIntent(Intent intent) {
        if (intent == null) {
            return;
        }

        Uri data = intent.getData();
        if (data == null
                || !"teleportviewer".equals(data.getScheme())
                || !"watch".equals(data.getHost())) {
            return;
        }

        String host = data.getQueryParameter("host");
        if (host == null || host.trim().isEmpty()) {
            Toast.makeText(this, R.string.invalid_address, Toast.LENGTH_LONG).show();
            return;
        }
        host = host.trim();

        int port;
        try {
            String portValue = data.getQueryParameter("port");
            port = Integer.parseInt(portValue == null || portValue.isEmpty() ? "9998" : portValue);
        } catch (NumberFormatException e) {
            port = -1;
        }

        if (port <= 0 || port > 65535) {
            Toast.makeText(this, R.string.invalid_address, Toast.LENGTH_LONG).show();
            return;
        }

        String name = data.getQueryParameter("name");
        if (name == null || name.trim().isEmpty()) {
            name = host;
        }

        open(name.trim(), host, port);
    }

    private static final class SourceAdapter extends ArrayAdapter<TeleportDiscovery.Source> {
        private final LayoutInflater inflater;

        SourceAdapter(Context context, List<TeleportDiscovery.Source> items) {
            super(context, 0, items);
            inflater = LayoutInflater.from(context);
        }

        @Override
        public View getView(int position, View convertView, ViewGroup parent) {
            View view = convertView;
            if (view == null) {
                view = inflater.inflate(R.layout.item_source, parent, false);
            }

            TeleportDiscovery.Source source = getItem(position);
            if (source != null) {
                TextView name = (TextView) view.findViewById(R.id.source_name);
                TextView detail = (TextView) view.findViewById(R.id.source_detail);
                name.setText(source.name);
                detail.setText(source.detail());
            }

            return view;
        }
    }
}
