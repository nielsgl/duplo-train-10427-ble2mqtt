"""Run the packaged Linux probe on a private session bus, without Bluetooth hardware."""
import json
import os
import signal
import subprocess
import threading
import unittest
from pathlib import Path

import dbus
import dbus.service as service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

ADAPTER = "/org/bluez/hci0"
ADDRESS = "A1:B2:C3:D4:E5:F6"
TRAIN = ADAPTER + "/dev_" + ADDRESS.replace(":", "_")
OTHER = ADAPTER + "/dev_11_22_33_44_55_77"
SERVICE = TRAIN + "/service0001"
CHAR = SERVICE + "/char0002"
SUFFIX = "-1212-efde-1623-785feabcd123"
PROPERTIES = "org.freedesktop.DBus.Properties"
ADAPTER_IF = "org.bluez.Adapter1"
DEVICE_IF = "org.bluez.Device1"
CHAR_IF = "org.bluez.GattCharacteristic1"
BATTERY = "0500010605"
GREEN = "0b00813411510104010700"
HORN = "0b00813411510107010000"
FORWARD = "0800813211510028"
BACKWARD = "08008132115100d8"
STOP = "0800813211510000"
SPEED_SUBSCRIBE = "0a004133000100000001"
SPEED_REQUEST = "0500213300"
SWITCH_OFF = "04000201"
unexpected_reverse = threading.Event()


class BlueZ(service.Object):
    """Export just the BlueZ methods exercised by the probe."""

    @service.method("org.freedesktop.DBus.ObjectManager", out_signature="a{oa{sa{sv}}}")
    def GetManagedObjects(self):
        return objects

    @service.method(PROPERTIES, in_signature="ss", out_signature="v")
    def Get(self, interface, key):
        return self.GetAll(interface)[key]

    @service.method(PROPERTIES, in_signature="s", out_signature="a{sv}")
    def GetAll(self, interface):
        return objects[self._object_path][interface]

    @service.method(PROPERTIES, in_signature="ssv")
    def Set(self, interface, key, value):
        # bluez-async reasserts Powered on each discovery.
        if (interface, key, value) != (ADAPTER_IF, "Powered", True):
            raise ValueError("Unexpected adapter change")

    @service.signal(PROPERTIES, signature="sa{sv}as")
    def PropertiesChanged(self, interface, values, invalidated):
        pass

    @service.method(ADAPTER_IF, in_signature="a{sv}")
    def SetDiscoveryFilter(self, filters):
        pass

    @service.method(ADAPTER_IF)
    def StartDiscovery(self):
        calls.append("scan")
        # A stale cached device stays in GetManagedObjects during a missed scan.
        if calls.count("scan") not in missed_scans:
            exports[TRAIN].PropertiesChanged(DEVICE_IF, {"RSSI": dbus.Int16(-55)}, [])
            if OTHER in objects:
                exports[OTHER].PropertiesChanged(DEVICE_IF, {"RSSI": dbus.Int16(-54)}, [])

    @service.method(ADAPTER_IF)
    def StopDiscovery(self):
        calls.append("stop scan")

    @service.method("org.bluez.AgentManager1", in_signature="os", sender_keyword="sender")
    def RegisterAgent(self, path, capability, sender):
        calls.append("register")
        if self._object_path != "/org/bluez" or capability != "NoInputNoOutput" or agent:
            raise ValueError("Unexpected agent")
        if failure == "registration":
            raise dbus.exceptions.DBusException("Denied", name="org.bluez.Error.NotAuthorized")
        agent.update(path=path, sender=sender)

    @service.method("org.bluez.AgentManager1", in_signature="o", sender_keyword="sender")
    def UnregisterAgent(self, path, sender):
        if agent != dict(path=path, sender=sender):
            raise ValueError("Unexpected agent")
        agent.clear()
        calls.append("unregister")

    @service.method(DEVICE_IF, sender_keyword="sender")
    def Pair(self, sender):
        calls.append("pair")
        if agent.get("sender") != sender:
            raise ValueError("Missing pairing agent")
        proxy = self.connection.get_object(sender, agent["path"], introspect=False)
        handler = dbus.Interface(proxy, "org.bluez.Agent1")
        if failure == "passkey":
            handler.RequestConfirmation(dbus.ObjectPath(TRAIN), dbus.UInt32(123456), timeout=3)
        else:
            target = OTHER if failure == "wrong_device" else self._object_path
            handler.RequestAuthorization(dbus.ObjectPath(target), timeout=3)
        calls.append("authorized")
        if failure == "pair":
            raise dbus.exceptions.DBusException("Rejected", name="org.bluez.Error.AuthenticationRejected")
        if failure != "unconfirmed":
            device.update(Connected=True, Paired=True, Bonded=True)

    @service.method(DEVICE_IF)
    def Connect(self):
        calls.append("connect")
        device["Connected"] = True

    @service.method(DEVICE_IF)
    def Disconnect(self):
        calls.append("disconnect")
        device["Connected"] = False

    @service.method(CHAR_IF)
    def StartNotify(self):
        calls.append("notify")
        if not device["Paired"]:
            raise dbus.exceptions.DBusException("Timeout waiting for reply",
                                                name="org.freedesktop.DBus.Error.NoReply")

    @service.method(CHAR_IF)
    def StopNotify(self):
        calls.append("stop notify")

    @service.method(CHAR_IF, in_signature="aya{sv}")
    def WriteValue(self, data, options):
        frame = bytes(data).hex()
        calls.append(frame)
        if frame == BACKWARD:
            unexpected_reverse.set()
        if frame == SPEED_REQUEST:
            self.PropertiesChanged(CHAR_IF, {"Value": dbus.ByteArray([5, 0, 0x45, 0x33, 0])}, [])
        if frame == SWITCH_OFF and failure != "no_poweroff":
            self.PropertiesChanged(CHAR_IF, {"Value": dbus.ByteArray([4, 0, 2, 0x30])}, [])
            missed_scans.add(calls.count("scan") + 1)
        if frame == BATTERY:
            level = 255 if failure == "battery" else 82
            self.PropertiesChanged(CHAR_IF, {"Value": dbus.ByteArray([6, 0, 1, 6, 6, level])}, [])


device = dict(Address=ADDRESS, AddressType="public", Name="DUPLO Train", ServicesResolved=True,
              Trusted=False, Blocked=False, LegacyPairing=False,
              UUIDs=dbus.Array(["00001623" + SUFFIX], signature="s"))
objects = {
    ADAPTER: {ADAPTER_IF: dict(Address="11:22:33:44:55:66", AddressType="public", Name="fake",
                               Alias="fake", Modalias="usb:v0BDAp8771d0001", Powered=True, Discovering=True)},
    TRAIN: {DEVICE_IF: device},
    SERVICE: {"org.bluez.GattService1": dict(UUID="00001623" + SUFFIX, Primary=True)},
    CHAR: {CHAR_IF: dict(UUID="00001624" + SUFFIX,
                         Flags=dbus.Array(["notify", "write-without-response"], signature="s"))},
}
agent = {}
calls = []
missed_scans = set()
SCAN = ["scan", "stop scan"]
PAIR = ["connect", "register", "pair", "authorized", "unregister"]


class ProbeTest(unittest.TestCase):
    def setUp(self):
        global failure
        failure = None
        device.update(Connected=False, Paired=False, Bonded=False)
        device["RSSI"] = dbus.Int16(-55)
        device["ManufacturerData"] = dbus.Dictionary(
            {dbus.UInt16(919): dbus.ByteArray([0, 0x21, 2, 255, 1, 0])}, signature="qv")
        agent.clear()
        calls.clear()
        missed_scans.clear()
        unexpected_reverse.clear()

    def probe(self, *, pair=False, target=ADDRESS, command=None, nearby=False):
        config = Path("/data/options.json")
        with config.open("x") as stream:
            json.dump(dict(adapter="hci0", scan_seconds=3, train_address=target, pair=pair,
                           allow_nearby_pairing=nearby), stream)
        self.addCleanup(config.unlink)
        # Only the child uses this address as its system bus.
        env = dict(os.environ, DBUS_SYSTEM_BUS_ADDRESS=os.environ["DBUS_SESSION_BUS_ADDRESS"])
        with subprocess.Popen(["duplo-probe"], env=env, text=True, stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=subprocess.STDOUT) as proc:
            try:
                # Bound the startup wait as well as the stdin command.
                signal.alarm(40)
                output = ""
                if command:
                    for line in proc.stdout:
                        output += line
                        if line.startswith("Ready."):
                            break
                    proc.stdin.write(json.dumps({"command": command}) + "\n")
                    proc.stdin.flush()
                output += proc.communicate(timeout=25)[0]
            finally:
                signal.alarm(0)
                if proc.poll() is None:
                    proc.kill()
            self.assertEqual(proc.returncode, 0, output)
            self.assertFalse(agent, output)
            return output

    def controller(self, *, bonded=True, auto=False):
        device.update(Paired=bonded, Bonded=bonded)
        config = Path("/data/options.json")
        with config.open("x") as stream:
            json.dump(dict(adapter="hci0", scan_seconds=3, train_address=ADDRESS, pair=False,
                           remote_control=True, auto_connect=auto, idle_minutes=1), stream)
        self.addCleanup(config.unlink)
        env = dict(os.environ, DBUS_SYSTEM_BUS_ADDRESS=os.environ["DBUS_SESSION_BUS_ADDRESS"])
        proc = subprocess.Popen(["duplo-probe"], env=env, text=True, stdin=subprocess.PIPE,
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        def cleanup():
            if proc.poll() is None:
                proc.kill()
            proc.communicate(timeout=3)
            signal.alarm(0)
        self.addCleanup(cleanup)
        signal.alarm(95 if auto else 35)

        def press(key):
            proc.stdin.write(json.dumps({"command": key}) + "\n")
            proc.stdin.flush()

        def expect(text):
            output = ""
            for line in proc.stdout:
                output += line
                if text in line:
                    return
            self.fail(f"Expected {text}: {output}")

        if auto:
            expect("Automatic connection")
            return proc, press, expect
        expect("Idle. Send play")
        press("forward")
        expect("Remote idle")
        self.assertEqual(calls, [])
        press("play")
        return proc, press, expect

    def test_auto_idle_shutdown_and_wake(self):
        proc, press, expect = self.controller(auto=True)
        expect("DRIVE ready")
        expect("SPEED moving=false")
        press("horn")
        expect("DRIVE sent Horn")
        expect("IDLE hub acknowledged switch-off")
        expect("AUTO waiting")
        self.assertEqual(calls, SCAN + ["connect", "notify", BATTERY, GREEN, SPEED_SUBSCRIBE,
                                        SPEED_REQUEST, HORN, SPEED_REQUEST, SWITCH_OFF, "disconnect", "scan"])
        press("forward")
        expect("Ignored input while disconnected")
        exports[TRAIN].PropertiesChanged(DEVICE_IF, {"RSSI": dbus.Int16(-53)}, [])
        expect("DRIVE ready")
        self.assertEqual(calls.count(BATTERY), 2)
        self.assertNotIn(FORWARD, calls)

    def test_auto_shutdown_unconfirmed_does_not_immediately_reconnect(self):
        global failure
        failure = "no_poweroff"
        proc, press, expect = self.controller(auto=True)
        expect("DRIVE ready")
        expect("IDLE shutdown unconfirmed")
        expect("AUTO waiting")
        self.assertEqual(calls.count(SWITCH_OFF), 1)
        # Reports from an awake hub must not wake it again.
        for _ in range(4):
            exports[TRAIN].PropertiesChanged(DEVICE_IF, {"RSSI": dbus.Int16(-55)}, [])
            unexpected_reverse.wait(timeout=1)
        self.assertEqual(calls.count("connect"), 1)

    def test_auto_accepts_only_a_fresh_bond_and_ignores_old_session_end(self):
        missed_scans.add(1)
        proc, press, expect = self.controller(auto=True)
        expect("AUTO waiting")
        press("backward")
        expect("Ignored input while disconnected")
        self.assertEqual(calls, ["scan"])
        exports[TRAIN].PropertiesChanged(DEVICE_IF, {"RSSI": dbus.Int16(-54)}, [])
        expect("DRIVE ready")
        press("end")
        expect("SPEED moving=false")
        press("horn")
        expect("DRIVE sent Horn")
        self.assertNotIn(BACKWARD, calls)
        self.assertNotIn("pair", calls)
        self.assertEqual(calls.count("scan"), 1)

    def test_controller_remote_session(self):
        proc, press, expect = self.controller()
        press("forward")
        expect("DRIVE ready")
        expect("Ignored stale")
        self.assertEqual(calls, SCAN + ["connect", "notify", BATTERY, GREEN, "stop notify"])
        for key in ["horn", "forward", "stop", "backward", "stop"]:
            press(key)
            expect("DRIVE sent " + key.title())
        press("end")
        expect("Session ended")
        self.assertEqual(calls[-6:], [HORN, FORWARD, STOP, BACKWARD, STOP, "disconnect"])

    def test_controller_reverses_and_stops_on_shutdown(self):
        proc, press, expect = self.controller()
        expect("DRIVE ready")
        press("forward")
        expect("DRIVE sent Forward")
        press("backward")
        expect("Stop before reversing")
        expect("DRIVE sent Backward")
        proc.terminate()
        proc.wait(timeout=4)
        self.assertEqual(calls[-5:], [FORWARD, STOP, BACKWARD, STOP, "disconnect"])

    def test_controller_stop_cancels_pending_reverse(self):
        proc, press, expect = self.controller()
        expect("DRIVE ready")
        press("forward")
        expect("DRIVE sent Forward")
        press("backward")
        expect("Stop before reversing")
        press("stop")
        expect("DRIVE sent Stop")
        # Give a mistakenly scheduled reversal time to reach the fake train.
        self.assertFalse(unexpected_reverse.wait(timeout=1.5))
        press("end")
        expect("Session ended")
        self.assertEqual(calls[-4:], [FORWARD, STOP, STOP, "disconnect"])

    def test_controller_automatic_stop(self):
        proc, press, expect = self.controller()
        expect("DRIVE ready")
        press("forward")
        expect("DRIVE sent Forward")
        press("horn")
        expect("DRIVE sent Horn")
        expect("DRIVE sent Stop")
        self.assertEqual(calls[-3:], [FORWARD, HORN, STOP])

    def test_controller_rejects_unbonded(self):
        proc, press, expect = self.controller(bonded=False)
        expect("Skipping device")
        press("end")
        expect("Session ended")
        self.assertEqual(calls, SCAN)

    def test_controller_never_replays_on_reconnect(self):
        proc, press, expect = self.controller()
        expect("DRIVE ready")
        press("forward")
        expect("DRIVE sent Forward")
        device.update(Connected=False)
        exports[TRAIN].PropertiesChanged(DEVICE_IF, {"Connected": dbus.Boolean(False)}, [])
        expect("Remote disconnected")
        press("backward")
        expect("DRIVE ready")
        press("end")
        expect("Session ended")
        self.assertEqual(calls.count(FORWARD), 1)
        self.assertNotIn(BACKWARD, calls)
        self.assertEqual(calls.count(BATTERY), 2)

    def test_unpaired_notification_failure(self):
        missed_scans.add(1)
        output = self.probe(target="", command="green")
        self.assertIn("LEGO notification subscription failed", output)
        self.assertIn("CONNECTED paired=false bonded=false", output)
        self.assertIn("Train was unpaired", output)
        self.assertNotIn("PASS", output)
        self.assertEqual(calls, SCAN * 2 + ["connect", "notify", "disconnect"])

    def test_nearby_requires_opt_in(self):
        missed_scans.add(1)
        self.assertIn("Nearby pairing is disabled", self.probe(target="", command="pair_nearby"))
        self.assertEqual(calls, SCAN)

    def test_nearby_waits_for_command_and_connects_first(self):
        output = self.probe(target="", command="pair_nearby", nearby=True)
        self.assertIn("Starting Scan", output)
        self.assertIn("PASS train battery=82%", output)
        self.assertEqual(calls, SCAN * 2 + PAIR + ["notify", BATTERY,
                                            "stop notify", "disconnect"])

    def test_nearby_rejects_weak_signal(self):
        device["RSSI"] = dbus.Int16(-75)
        self.assertIn("Nearby pairing requires", self.probe(target="", command="pair_nearby", nearby=True))
        self.assertEqual(calls, SCAN * 2)

    def test_nearby_rejects_different_hub(self):
        device["ManufacturerData"][dbus.UInt16(919)] = dbus.ByteArray([0, 0x40])
        self.assertIn("Nearby pairing requires", self.probe(target="", command="pair_nearby", nearby=True))
        self.assertEqual(calls, SCAN * 2)

    def test_nearby_rejects_two_trains(self):
        objects[OTHER] = {DEVICE_IF: dict(device, Address="11:22:33:44:55:77")}
        self.addCleanup(objects.pop, OTHER)
        output = self.probe(target="", command="pair_nearby", nearby=True)
        self.assertIn("Multiple LEGO hubs", output)
        self.assertEqual(calls, SCAN * 2)

    def test_nearby_skips_already_paired_train(self):
        device.update(Paired=True, Bonded=True)
        output = self.probe(target="", command="pair_nearby", nearby=True)
        self.assertIn("PASS train battery=82%", output)
        self.assertEqual(calls, SCAN * 2 + ["connect", "notify", BATTERY, "stop notify", "disconnect"])

    def test_pair_once_then_delayed_remote(self):
        missed_scans.add(2)
        output = self.probe(pair=True, command="green")
        self.assertIn("PAIR paired=true bonded=true", output)
        self.assertEqual(output.count("PASS train battery=82%"), 2, output)
        cleanup = ["stop notify", "disconnect"]
        self.assertEqual(calls, SCAN + PAIR + ["notify", BATTERY] + cleanup
                         + SCAN * 2 + ["connect", "notify", BATTERY, GREEN] + cleanup)

    def test_existing_connection_untouched(self):
        device["Connected"] = True
        self.assertIn("Already connected", self.probe(pair=True))
        self.assertEqual(calls, SCAN)

    def test_sleeping_train_never_pairs_from_cache(self):
        missed_scans.update([1, 2, 3])
        output = self.probe(pair=True, command="green")
        self.assertEqual(output.count("No fresh LEGO advertisement"), 2, output)
        self.assertEqual(calls, SCAN * 3)

    def test_wrong_address(self):
        self.assertIn("No matching train", self.probe(pair=True, target="11:22:33:44:55:66"))
        self.assertEqual(calls, SCAN)

    def test_no_pair_if_registration_denied(self):
        global failure
        failure = "registration"
        self.assertIn("Cannot register temporary", self.probe(pair=True))
        self.assertEqual(calls, SCAN + ["connect", "register", "disconnect"])

    def test_agent_rejects_another_device(self):
        global failure
        failure = "wrong_device"
        self.assertIn("PAIR rejected", self.probe(target="", command="pair_nearby", nearby=True))
        self.assertEqual(calls, SCAN * 2 + ["connect", "register", "pair", "unregister", "disconnect"])

    def test_agent_rejects_numeric_comparison(self):
        global failure
        failure = "passkey"
        self.assertIn("PAIR rejected", self.probe(pair=True))
        self.assertEqual(calls, SCAN + ["connect", "register", "pair", "unregister", "disconnect"])

    def test_pair_rejected(self):
        global failure
        failure = "pair"
        self.assertIn("BlueZ pairing failed", self.probe(pair=True))
        self.assertEqual(calls, SCAN + PAIR + ["disconnect"])

    def test_pair_needs_confirmation(self):
        global failure
        failure = "unconfirmed"
        self.assertIn("Pairing not confirmed", self.probe(pair=True))
        self.assertEqual(calls, SCAN + PAIR + ["disconnect"])

    def test_invalid_battery_blocks_green(self):
        global failure
        failure = "battery"
        missed_scans.add(1)
        device.update(Paired=True, Bonded=True)
        output = self.probe(command="green")
        self.assertIn("No battery reply", output)
        self.assertNotIn("PASS", output)
        self.assertEqual(calls, SCAN * 2 + ["connect", "notify", BATTERY, "stop notify", "disconnect"])


if __name__ == "__main__":
    DBusGMainLoop(set_as_default=True)
    name = service.BusName("org.bluez", bus=dbus.SessionBus(), do_not_queue=True)
    exports = {path: BlueZ(name, path) for path in ["/", "/org/bluez", OTHER, *objects]}
    loop = GLib.MainLoop()
    threading.Thread(target=loop.run, daemon=True).start()
    try:
        unittest.main()
    finally:
        loop.quit()
