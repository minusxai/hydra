"""Run as root only on a disposable Linux test VM with Docker, iproute2,
curl, kernel WireGuard and wireguard-tools. See docs/verification.md.
"""
import json
import os
from contextlib import ExitStack
from pathlib import Path
import subprocess as sp
import sys
import tempfile
import time

if not __debug__ or os.geteuid() or len(sys.argv) != 2:
    sys.exit("Usage: sudo python3 test/wireguard.py /path/to/linux/hydra")
binary = Path(sys.argv[1]).resolve(strict=True)
network = ["--provider", "wireguard", "--interface", "wg0"]
url = "http://10.8.0.1:8787"


def run(*args, data=None, reject=False, cwd=None):
    result = sp.run(args, cwd=cwd, input=data, stdout=sp.PIPE, text=True, timeout=60,
                    stderr=sp.PIPE if reject else None)
    if reject:
        assert result.returncode > 0, f"Expected rejection from {args[0]}"
    else:
        result.check_returncode()
    return result.stdout.strip()


def stop(proc):
    if proc.poll() is None:
        proc.terminate()
        proc.wait(timeout=10)


def wait_for(description, check):
    end = time.monotonic() + 60
    while time.monotonic() < end:
        if result := check():
            return result
        time.sleep(0.3)
    raise TimeoutError(description)


class Peer:
    def __init__(self, stack, root, number):
        self.stack = stack
        self.name = f"hydra-{os.getpid()}-{number}"
        self.ip = f"10.8.0.{number}"
        self.underlay = f"172.31.254.{number}"
        self.dir = root / self.name
        self.dir.mkdir()
        self.prefix = ["ip", "netns", "exec", self.name]
        run("ip", "netns", "add", self.name)
        stack.callback(run, "ip", "netns", "del", self.name)
        self.call("ip", "link", "set", "lo", "up")
        self.call("ip", "link", "add", "wg0", "type", "wireguard")
        self.call("ip", "addr", "add", self.ip + "/24", "dev", "wg0")
        self.secret = run("wg", "genkey") + "\n"
        self.key = self.configure(self.secret)
        self.call("ip", "link", "set", "wg0", "up")

    def call(self, *args, **kwargs):
        return run(*self.prefix, *args, **kwargs)

    def configure(self, secret):
        self.call("wg", "set", "wg0", "listen-port", "51820", "private-key",
                  "/dev/stdin", data=secret)
        return self.call("wg", "show", "wg0", "public-key")

    def link(self, other, key):
        self.call("wg", "set", "wg0", "peer", key, "allowed-ips", other.ip + "/32",
                  "endpoint", other.underlay + ":51820")

    def setup(self, *args, reject=False):
        self.call(binary, "setup", *args, cwd=self.dir, reject=reject)

    def start(self, role):
        proc = sp.Popen([*self.prefix, binary, role], cwd=self.dir, stdout=sp.DEVNULL)
        self.stack.callback(stop, proc)
        if role == "hub":
            self.call(
                "curl", "--retry", "6", "--retry-connrefused", "--retry-delay", "1",
                "--noproxy", "*", "-fs", "-H", "X-Hydra: 1", url + "/api/state")
        return proc

    def api(self, path="state", expected=200, **body):
        args = ["-H", "Content-Type: application/json", "-d", json.dumps(body)] if body else []
        response = self.call("curl", "-sS", "--noproxy", "*", "--max-time", "12", "-w", "%{http_code}",
                             "-H", "X-Hydra: 1", *args, url + "/api/" + path)
        assert response[-3:] == str(expected), (path, response[-3:])
        return json.loads(response[:-3]) if expected == 200 else None

    def job(self, command, output, **placement):
        jid = self.api("jobs", command=command, **placement)["id"]
        result = wait_for("job completion", lambda: next(
            (j for j in self.api()["jobs"] if j["id"] == jid and j.get("ended")), None))
        assert result["status"] == "succeeded" and output in result["log"], result["status"]


with ExitStack() as cleanup:
    root = Path(cleanup.enter_context(tempfile.TemporaryDirectory()))
    hub, worker = (Peer(cleanup, root, n) for n in (1, 2))
    run("ip", "link", "add", "underlay", "netns", hub.name,
        "type", "veth", "peer", "name", "underlay", "netns", worker.name)
    for peer, remote in [(hub, worker), (worker, hub)]:
        peer.call("ip", "addr", "add", peer.underlay + "/30", "dev", "underlay")
        peer.call("ip", "link", "set", "underlay", "up")
        peer.link(remote, remote.key)

    hub.setup("hub", *network)
    for flags in [[], ["--key", hub.key]]:
        hub.setup("allow", worker.ip, *flags, reject=True)
    for flags in [[], ["--key", worker.key]]:
        worker.setup("join", hub.ip, *network, *flags, reject=True)
    assert not (worker.dir / "config-worker.json").exists()
    allow = ["allow", worker.ip, "--key", worker.key]
    hub.call("ip", "addr", "add", "10.8.0.99/24", "dev", "wg0", "label", "wg0:1")
    hub.setup(*allow, reject=True)
    hub.call("ip", "addr", "del", "10.8.0.99/24", "dev", "wg0")
    hub.call("wg", "set", "wg0", "peer", worker.key, "allowed-ips", "10.8.0.0/24")
    hub.setup(*allow, reject=True)
    hub.link(worker, worker.key)
    hub.setup(*allow)
    hub.setup(*allow, reject=True)
    worker.setup("join", hub.ip, *network, "--key", hub.key)
    print("Passed enrollment, missing/wrong keys, duplicate, secondary IPv4 and broad route checks")

    config = hub.dir / "config-hub.json"
    cfg = json.loads(config.read_text())
    device, = [i for i, d in cfg["devices"].items() if d["node"] == worker.key]
    proc = hub.start("hub")
    worker.start("worker")
    wait_for("worker online", lambda: any(d["id"] == device and d.get("online")
                                         for d in worker.api()["devices"]))
    status = ["env", f"HOME={worker.dir}", binary, "client", "status", hub.ip, *network, "--key"]
    worker.call(*status, worker.key, reject=True)
    assert "online" in worker.call(*status, hub.key)
    # Malformed live state must never fall back to the last good map.
    hub.call("wg", "set", "wg0", "peer", worker.key, "allowed-ips", "10.8.0.0/24")
    worker.api(expected=503)
    hub.link(worker, worker.key)
    worker.api()
    print("Passed client status, live peer-table failure and recovery")
    # No route to this other /32. The approved peer must remain usable.
    unrelated = run("wg", "pubkey", data=run("wg", "genkey") + "\n")
    hub.call("wg", "set", "wg0", "peer", unrelated, "allowed-ips", "10.9.0.4/32")
    worker.api()
    hub.call("wg", "set", "wg0", "peer", unrelated, "remove")
    volume = worker.api("volumes", name="wg-smoke", device=device, disk=1)["id"]
    wait_for("volume ready", lambda: any(v["id"] == volume and v["status"] == "ready"
                                         for v in worker.api()["volumes"]))
    worker.job("echo wg-ok > proof.txt && cat proof.txt", "wg-ok", volume=volume)
    worker.job("grep -qx wg-ok proof.txt && echo readback", "readback", volume=volume)
    worker.api("delete", id=volume)
    wait_for("volume deletion", lambda: all(v["id"] != volume for v in worker.api()["volumes"]))
    print("Passed hub, worker, Docker jobs, volume write, readback and deletion")

    # Reuse the same IP on a working tunnel with an unapproved key.
    hub.call("wg", "set", "wg0", "peer", worker.key, "remove")
    replacement = worker.configure(run("wg", "genkey") + "\n")
    hub.link(worker, replacement)
    worker.api(expected=403)
    hub.call("wg", "set", "wg0", "peer", replacement, "remove")
    worker.configure(worker.secret)
    hub.link(worker, worker.key)
    worker.api()
    stop(proc)
    del cfg["devices"][device]
    config.write_text(json.dumps(cfg))
    proc = hub.start("hub")
    worker.api(expected=403)
    stop(proc)
    hub.setup(*allow)
    hub.start("hub")
    worker.job("echo recovered", "recovered", device=device)
    print("Passed immediate key rejection, restoration, revocation, re-enrollment and recovery")
