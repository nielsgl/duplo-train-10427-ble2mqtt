# DUPLO Bluetooth Probe

This diagnostic app tests the Home Assistant OS host's Bluetooth adapter directly through BlueZ over D-Bus. The default diagnostic mode has no motor commands. Remote control supports automatic connection or a manually started test session. Neither mode needs MQTT credentials, USB passthrough, an HTTP server or an HA API token. Sharing the host system bus is a meaningful permission. Install only from a source you trust.

## Drive with a STYRBAR remote

1. Complete the battery test and pairing below first. Turn pairing off and run another probe. Copy the address shown **after reconnection**, with `paired=true bonded=true`. The initial advertisement may use a temporary address.
2. Stop the app. Set `train_address` to that bonded address, both pairing options to off, `scan_seconds` to 5 and `remote_control` to on.
3. Choose one of the following setups. Replace every `REMOTE_DEVICE_ID` in the YAML with your ZHA switch device ID and every `REPOSITORY_duplo_probe` with the installed app slug. Existing lighting actions and Zigbee bindings can still respond.
   - **Everyday use** — Turn on `auto_connect`, save and start the app. Enable **Start on boot**. Create a Home Assistant automation using [styrbar-auto.yaml](https://github.com/nielsgl/duplo-train-10427-ble2mqtt/blob/codex/ha-bluetooth-probe/examples/styrbar-auto.yaml). The app waits for fresh advertisements from the bonded train. Keep the old timed script idle.
   - **Timed test** — Leave `auto_connect` off, save and start. Disable the automatic remote automation if installed. Create and run a Home Assistant script using [styrbar-drive.yaml](https://github.com/nielsgl/duplo-train-10427-ble2mqtt/blob/codex/ha-bluetooth-probe/examples/styrbar-drive.yaml). It sends `play` and listens for 15 minutes.
4. Put the train on a clear track on the floor, close the LEGO app and wake the train. Wait for a green light and `DRIVE ready`. Test the horn first. Use short taps.

| Button | Action |
| --- | --- |
| Right | Forward at 40% power |
| Left | Backward at 40% power |
| Top (brighter) | Horn |
| Bottom (dimmer) | Stop, including during a direction change |

The app holds one connection, checks for a battery reply before accepting input and ignores early presses. Each direction runs for up to eight seconds before the app sends stop. Repeating the same direction while moving does not extend the timer. Changing direction sends stop, then waits 1.2 seconds. Pressing bottom cancels that change. A lost connection requires a fresh battery reply and a new press.

The stop timer runs on the NAS. A lost link can prevent delivery. Keep the train within reach and use its physical power button if necessary. To return to diagnostics, stop the train, disable the automation, stop the app, turn off both `auto_connect` and `remote_control` and restart it.

### Automatic idle shutdown

In automatic mode the app waits for the train between uses. Only a fresh signal from the named, paired and bonded address can start a connection. Turning the train off ends the link. Turning it on again starts a fresh check, without replaying commands.

The `idle_minutes` setting defaults to 15 and accepts 1–60. Remote commands, the motor stopping and motion measured on the 10427 speedometer (port 0x33) reset this timer. Repeated stationary readings do not reset it. At expiry the app requests a final speed sample and allows two seconds for a response. If the last reported speed is nonzero it defers shutdown. If the hub has never reported speed, it uses remote inactivity and the controller's stopped state.

The app requests [LEGO Hub Switch Off](https://lego.github.io/lego-ble-wireless-protocol-docs/3-GATT.html#hub-actions) only while idle. Check logs for a hub acknowledgement or a link closure. A lost connection alone cannot prove power-off. If the request goes unanswered the app disconnects and waits for two scan windows with no train signal before reconnecting. In this case leave the train off for at least three scan windows before waking it again. Stop the app first if you want to use another Bluetooth controller.

## First test

1. Check **Settings → Connectivity → Bluetooth → Adapters** for the local controller name. The default is `hci0`. Remote ESPHome proxies are unsupported.
2. Close the LEGO app, power on one DUPLO 10427 near the controller and start this app manually. Open **Logs**. Startup runs one probe. Allow the full 15-second scan and time for GATT discovery.
3. Look for `ADAPTER`, `SCAN`, `LEGO`, `CONNECTED`, `GATT` and finally `PASS train battery=…%`. Only the last line proves a two-way protocol exchange. The link is released after each test. The app waits for another request. Stop it when done.

## Options and troubleshooting

- **adapter** selects a local BlueZ controller by name. Check host D-Bus access and HA's adapter list if the first step fails. Never start a second Bluetooth daemon.
- **scan_seconds** is 3–60. Only fresh sightings count. The app requests a temporary LE discovery session on the powered adapter. BlueZ shares discovery between clients. The app does not change HA's configured scan mode.
- **train_address** defaults to empty. Automatic connection requires one fresh LEGO candidate with both DUPLO and Train in its name. For unnamed or ambiguous devices, compare scans with the train off and on, then set its exact Bluetooth address. The app skips existing connections. Logs contain LEGO addresses, so redact before sharing.
- **pair** defaults to false. Normal BlueZ security handling still applies. If connection succeeds but notifications or battery fail, check the selected device and close other controllers. For a confirmed train address only, you can enable explicit BlueZ pairing. This can persist a bond on the host. For explicit pairing the app connects and checks the LEGO characteristic first. It registers a temporary BlueZ agent on the connection that requests pairing, then unregisters it. It only accepts Just Works authorization for the selected device. It rejects PINs, numeric comparisons, other devices and service requests. It never requests the default agent role. The app never removes bonds or resets the adapter. Restart after changing options.

### If you see CONNECTED but no battery reading

1. Check the last failure. A timeout enabling notifications means the app could not subscribe to replies. It does not establish why. No battery request or LED command was sent in that case.
2. If the train was unpaired and you want to try pairing, stop the app, set `train_address` to the verified train address and enable `pair`. Save, wake the train and start the app. **Startup can pair immediately.** The option stays enabled until you turn it off.
3. Look for `PAIR paired=true` after a new pairing request. `bonded=true` means BlueZ reports a stored bond. The app skips the pairing request for an already paired train. If pairing fails, check the app log for agent registration and the Home Assistant Host log for messages from bluetoothd. Do not clear other devices or reset the adapter.
4. After a successful battery reply, stop the app, turn `pair` off, save and start again to test reconnection. Turning it off prevents new explicit pairing requests and leaves existing bonds in place.

### If the train changes address on power-up

Use this only when you can identify the single train next to the adapter. A name and signal strength alone cannot establish identity. Pairing may store a bond on the host.

1. Stop the probe, clear `train_address`, leave `pair` off and enable `allow_nearby_pairing`. Save and start the app. In this mode startup only scans. Wait for Ready.
2. With other LEGO hubs off and the LEGO app closed, power on the train beside the adapter. Send `command: pair_nearby` once via the action below. Each call uses a fresh scan of up to ten seconds. It requires exactly one LEGO device, named DUPLO Train, advertising the LEGO service and the observed train type byte `0x21` with signal strength at least −65 dBm. The app checks the LEGO characteristic before requesting pairing. Neither the remote nor startup sends this command.
3. Check `LINK`, `PAIR`, `CONNECTED`, `GATT` and the battery result. If the device is already paired the app skips the pairing request. Stop the app and turn off `allow_nearby_pairing` when done. A normal `probe` with the address blank can then test whether the same train reconnects after power cycling.

## Repeat a test

In **Developer tools → Actions**, choose **Home Assistant Supervisor → Write data to app stdin**. Select the running app and send a map containing `command: probe`. In YAML, replace the example slug with the actual app slug from its URL.

```yaml
action: hassio.app_stdin
data:
  app: REPOSITORY_duplo_probe
  input:
    command: probe
```

Use `scan` to list nearby LEGO candidates only. Use `green` to repeat the battery check and request a green light on success. Look at the train to verify the LED. Wait for Ready between tests.

The optional [STYRBAR script blueprint](https://github.com/nielsgl/duplo-train-10427-ble2mqtt/blob/codex/ha-bluetooth-probe/examples/styrbar-probe.yaml) listens for a single right-arrow tap during a manually started two-minute window. Existing light actions can still fire. The script ignores the other buttons and sends no motor commands.

For `green` only, if the first scan sees no LEGO devices and `scan_seconds` is at most 15, the app scans once more. This gives a waking train up to 30 seconds at the default setting. It never retries pairing, connection or a write within that command.
