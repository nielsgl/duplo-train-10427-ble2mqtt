# DUPLO Bluetooth Probe

This diagnostic app tests the Home Assistant OS host's Bluetooth adapter directly through BlueZ over D-Bus. It has no motor control, MQTT credentials, USB passthrough, HTTP server or HA API token requirement. Sharing the host system bus is a meaningful permission. Install only from a source you trust.

## First test

1. Check **Settings → Connectivity → Bluetooth → Adapters** for the local controller name. The default is `hci0`. Remote ESPHome proxies are unsupported.
2. Close the LEGO app, power on one DUPLO 10427 near the controller and start this app manually. Open **Logs**. Startup runs one probe. Allow the full 15-second scan and time for GATT discovery.
3. Look for `ADAPTER`, `SCAN`, `LEGO`, `CONNECTED`, `GATT` and finally `PASS train battery=…%`. Only the last line proves a two-way protocol exchange. The link is released after each test. The app waits for another request. Stop it when done.

## Options and troubleshooting

- **adapter** selects a local BlueZ controller by name. Check host D-Bus access and HA's adapter list if the first step fails. Never start a second Bluetooth daemon.
- **scan_seconds** is 3–60. Only fresh sightings count. The app requests a temporary LE discovery session on the powered adapter. BlueZ shares discovery between clients. The app does not change HA's configured scan mode.
- **train_address** defaults to empty. Automatic connection requires one fresh LEGO candidate with both DUPLO and Train in its name. For unnamed or ambiguous devices, compare scans with the train off and on, then set its exact Bluetooth address. The app skips existing connections. Logs contain LEGO addresses, so redact before sharing.
- **pair** defaults to false. Normal BlueZ security handling still applies. If connection succeeds but notifications or battery fail, check the selected device and close other controllers. For a confirmed train address only, you can enable explicit BlueZ pairing. This can persist a bond on the host. Pairing may require a host agent. The app never removes bonds or resets the adapter. Restart after changing options.

## Repeat a test

In **Developer tools → Actions**, choose **Home Assistant Supervisor → Write data to app stdin**. Select the running app and send a map containing `command: probe`. In YAML, replace the example slug with the actual app slug from its URL.

```yaml
action: hassio.app_stdin
data:
  app: REPOSITORY_duplo_probe
  input:
    command: probe
```

Use `scan` to list nearby LEGO candidates only. Use `green` to repeat the battery check and request a green light on success. Look at the train to verify the LED. Wait for Ready between tests. The optional [STYRBAR script blueprint](https://github.com/nielsgl/duplo-train-10427-ble2mqtt/blob/codex/ha-bluetooth-probe/examples/styrbar-probe.yaml) listens for a single right-arrow tap during a manually started two-minute window. Existing light actions can still fire. The script ignores the other buttons and sends no motor commands.
