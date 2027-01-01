"""Exercise Native Messaging without touching Chrome registration or a live queue."""
import argparse
import ctypes
from hashlib import sha256
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
from queue import Queue
import shutil
import struct
import subprocess
import tempfile
import threading
import time
import uuid

ORIGIN = "chrome-extension://" + "a" * 32 + "/"
BODY = bytes(range(256)) * 40960
CUT = 7 * 1024 * 1024
TOKEN = '"vezru-test-v1"'


def metrics(process):
    class Counters(ctypes.Structure):
        _fields_ = [("length", ctypes.c_uint32), ("faults", ctypes.c_uint32)] + [
            (name, ctypes.c_size_t) for name in
            ("peak", "working", "pool_peak", "pool", "nonpaged_peak", "nonpaged", "commit", "commit_peak", "private")
        ]

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    handle = ctypes.c_void_p(int(process._handle))
    counters = Counters()
    counters.length = ctypes.sizeof(counters)
    created, exited, system, user = (ctypes.c_uint64() for _ in range(4))
    if not kernel.K32GetProcessMemoryInfo(handle, ctypes.byref(counters), counters.length):
        return {}
    result = {"workingSetBytes": counters.working, "peakWorkingSetBytes": counters.peak,
              "privateCommitBytes": counters.private}
    if kernel.GetProcessTimes(handle, ctypes.byref(created), ctypes.byref(exited), ctypes.byref(system), ctypes.byref(user)):
        result["cpuSeconds"] = (user.value + system.value) / 10_000_000
    return result


class NativeHost:
    def __init__(self, executable, config, fixtures=True, origin=ORIGIN):
        args = ["--fixture", str(config)] if fixtures else []
        self.process = subprocess.Popen(
            [str(executable), *args, origin, "--parent-window=0"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            creationflags=subprocess.CREATE_NO_WINDOW,
        )
        self.messages = Queue()
        self.sequence = 0
        self.reader = threading.Thread(target=self.read_frames, daemon=True)
        self.reader.start()

    def read_frames(self):
        while True:
            header = self.process.stdout.read(4)
            if not header:
                break
            if len(header) != 4:
                self.messages.put(AssertionError("Partial response header"))
                break
            size, = struct.unpack("=I", header)
            if not 1 <= size <= 256 * 1024:
                self.messages.put(AssertionError("Unexpected host stdout"))
                break
            try:
                self.messages.put(json.loads(self.process.stdout.read(size)))
            except ValueError as error:
                self.messages.put(error)
                break

    def raw(self, frame, split=False):
        if not split:
            self.process.stdin.write(frame)
            self.process.stdin.flush()
            return
        for byte in frame:
            self.process.stdin.write(bytes([byte]))
            self.process.stdin.flush()

    def send(self, command, split=False, **args):
        self.sequence += 1
        identifier = str(self.sequence)
        message = json.dumps({"id":identifier, "command":command, **args}).encode()
        self.raw(struct.pack("=I", len(message)) + message, split)
        return identifier

    def receive(self, identifier, timeout=20):
        limit = time.monotonic() + timeout
        while True:
            result = self.messages.get(timeout=max(0.1, limit-time.monotonic()))
            if isinstance(result, Exception):
                raise result
            if result.get("type") == "ack" and result.get("id") == identifier:
                return result
            if time.monotonic() > limit:
                raise AssertionError("Timed out waiting for acknowledgment")

    def call(self, command, **args):
        result = self.receive(self.send(command, **args))
        assert result["ok"], result
        return result["data"]

    def close(self, force=False):
        if self.process.poll() is None:
            if force:
                self.process.kill()
            else:
                self.process.stdin.close()
        self.process.wait(timeout=15)
        self.reader.join(timeout=3)
        self.process.stdout.close()
        self.process.stderr.close()


def wait_for(host, job, expected, seconds=20):
    limit = time.monotonic() + seconds
    while time.monotonic() < limit:
        current = host.call("details", job=job)
        if current["state"] == expected:
            return current
        time.sleep(0.1)
    raise AssertionError((expected, current))


def verify(executable, production):
    requests = []
    sent_prefix = threading.Event()
    release = threading.Event()

    class Fixture(BaseHTTPRequestHandler):
        def do_GET(self):
            span = self.headers.get("Range")
            if span:
                unit, interval = span.split("=", 1)
                first, last = interval.split("-", 1)
                assert unit == "bytes" and first
                offset = int(first)
                end = min(int(last), len(BODY)-1) if last else len(BODY)-1
            else:
                offset, end = 0, len(BODY)-1
            drop = span is None and not requests
            requests.append((self.path, offset, span))
            self.send_response(206 if span else 200)
            self.send_header("Content-Length", str(end-offset+1))
            self.send_header("ETag", TOKEN)
            self.send_header("Content-Type", "application/octet-stream")
            if span:
                validator = self.headers.get("If-Range")
                assert validator is None or validator == TOKEN
                self.send_header("Content-Range", f"bytes {offset}-{end}/{len(BODY)}")
            self.end_headers()
            try:
                self.wfile.write(BODY[offset:CUT] if drop else BODY[offset:end+1])
                self.wfile.flush()
                if drop:
                    sent_prefix.set()
                    release.wait(20)
            except OSError:
                pass

        def log_message(self, *_args):
            pass

    test_parent = Path(os.environ.get("VEZRU_TEST_ROOT", tempfile.gettempdir()))
    test_parent.mkdir(parents=True, exist_ok=True)
    test_parent = test_parent.resolve(strict=True)
    if test_parent.is_symlink():
        raise RuntimeError("native test parent must not be a reparse point")
    root = test_parent / f"vezru-m46-native-{uuid.uuid4().hex}"
    root.mkdir()
    owner_manifest = root / "owner.json"
    owner_manifest.write_text(json.dumps({"tool":"VezruNativeVerification","schema":1}), encoding="utf-8")
    with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        config = root / "vezru-host.json"
        config.write_text(json.dumps({"extensionId":"a"*32,
                                      "stateDirectory":str(root/"queue"),
                                      "destinationRoot":str(root/"files")}), encoding="utf-8")
        url = f"http://127.0.0.1:{server.server_port}"
        copied = root / "vezru-host.exe"
        shutil.copy2(production, copied)
        test_production = NativeHost(copied, config, fixtures=False)
        try:
            assert test_production.call("hello", version=1)["protocol"] == 1
            refused = test_production.receive(test_production.send(
                "submit", url=url+"/a.zip", destination=5, token=uuid.uuid4().hex, deferred=False))
            assert not refused["ok"] and refused["error"]["code"] == "Network", refused
            assert requests == []
        finally:
            test_production.close()

        wrong_origin = NativeHost(executable, config, origin=ORIGIN.replace("a"*32,"b"*32))
        wrong_origin.process.wait(timeout=5)
        assert wrong_origin.process.returncode != 0 and wrong_origin.messages.empty()
        wrong_origin.close()
        launched = time.perf_counter()
        control = NativeHost(executable, config)
        next_host = None
        try:
            first = control.receive(control.send("hello", version=1, split=True))
            assert first["ok"] and first["data"]["protocol"] == 1, first
            started = time.perf_counter() - launched
            idle_before = metrics(control.process)
            time.sleep(5)
            idle = metrics(control.process)
            busy = NativeHost(executable, config)
            try:
                denied = busy.receive(busy.send("hello", version=1))
                assert denied["error"]["code"] == "Owned", denied
            finally:
                busy.close()
            first_input = dict(url=url+"/first.zip", destination=5, filename="one.zip",
                               token=uuid.uuid4().hex, deferred=False)
            one = control.call("submit", **first_input)
            assert sent_prefix.wait(10)
            second_input = dict(url=url+"/second.zip", destination=5, filename="two.zip",
                                token=uuid.uuid4().hex, deferred=True)
            two = control.call("submit", **second_input)
            assert two["state"] == "Deferred"
            assert control.call("submit", **second_input)["id"] == two["id"]
            x = control.send("details", job=one["id"])
            y = control.send("details", job=two["id"])
            assert control.receive(x)["ok"] and control.receive(y)["ok"]
            stale = control.receive(control.send("act", job=one["id"], generation="0", action="Pause"))
            assert stale["error"]["code"] == "Stale"
            assert len(requests) == 1 and not list((root/"files/Archives").iterdir())
            limit = time.monotonic()+15
            while time.monotonic()<limit:
                sample = control.call("details", job=one["id"])
                if int(sample["durable"]) == CUT:
                    break
                time.sleep(0.15)
            else:
                raise AssertionError("70 percent checkpoint did not become durable")
            transferring = metrics(control.process)
            control.close(force=True)
            release.set()
            next_host = NativeHost(executable, config)
            assert next_host.call("hello", version=1)["protocol"] == 1
            assert next_host.call("submit", **second_input)["id"] == two["id"]
            assert next_host.call("details", job=two["id"])["state"] == "Deferred"
            assert int(wait_for(next_host, one["id"], "Complete")["reused"]) == CUT
            assert len(requests) == 2 and requests[1][1] == CUT
            next_host.call("act", job=two["id"], generation="0", action="Start")
            wait_for(next_host, two["id"], "Complete")
            assert len(requests) == 3
            for leaf in ["one.zip", "two.zip"]:
                assert sha256((root/"files/Archives"/leaf).read_bytes()).digest() == sha256(BODY).digest()
            assert next_host.call("submit", **first_input)["id"] == one["id"]
            assert len(requests) == 3
            assert next_host.call("clearHistory")["accepted"] == 2
            assert sorted(p.name for p in (root/"files/Archives").iterdir()) == ["one.zip","two.zip"]
            assert next_host.call("submit", **first_input)["removed"] == one["id"]

            next_host.call("setTransferMode", adaptiveRanges=True, saveData=False)
            range_count = sum(item[2] is not None for item in requests)
            adaptive = next_host.call("submit", url=url+"/adaptive.zip", destination=5,
                                      filename="adaptive.zip", token=uuid.uuid4().hex, deferred=False)
            wait_for(next_host, adaptive["id"], "Complete")
            new_ranges = [item for item in requests if item[2] is not None]
            assert len(new_ranges) > range_count and any(item[2].startswith("bytes=0-") for item in new_ranges), requests
            assert sha256((root/"files/Archives"/"adaptive.zip").read_bytes()).digest() == sha256(BODY).digest()

            for index in range(25):
                next_host.call("submit", url=url+"/page.zip", destination=5,
                          filename=f"page-{index}.zip", token=uuid.uuid4().hex, deferred=True)
            page = next_host.call("list",scope="transfers")
            assert page["total"] == 25 and len(page["jobs"]) == 24 and page["cursor"]
            tail = next_host.call("list",scope="transfers",cursor=page["cursor"])
            assert len(tail["jobs"]) == 1 and tail["cursor"] is None
            next_host.send("submit", url=url+"/wrong.zip", destination=5, token=uuid.uuid4().hex,
                           deferred=False,path="unapproved")
            assert next_host.receive("")["error"]["code"] == "InvalidMessage"
            next_host.raw(struct.pack("=I", 256*1024+1))
            assert next_host.receive("")["error"]["code"] == "Framing"
            print(json.dumps({"startSeconds": started, "idleBefore": idle_before,
                              "idleAfterFiveSeconds": idle, "stalledTransfer": transferring}))
        finally:
            release.set()
            if next_host:
                next_host.close()
            if control.process.poll() is None:
                control.close()
            server.shutdown()
            worker.join()
            try:
                owner = json.loads(owner_manifest.read_text(encoding="utf-8"))
                if owner.get("tool") != "VezruNativeVerification" or owner.get("schema") != 1:
                    raise RuntimeError("native test ownership marker changed; retaining the directory")
                if root.parent != test_parent or root.is_symlink():
                    raise RuntimeError("native test root moved or became a reparse point")
                if any(item.is_symlink() for item in root.rglob("*")):
                    raise RuntimeError("native test root contains a reparse point; retaining it")
                shutil.rmtree(root)
            except (OSError, RuntimeError, ValueError) as error:
                print(json.dumps({"temporary_cleanup":"retained","reason":str(error)}))

    print("Native host passed origin isolation, framing, owner lock, 70% process recovery, deferred starts,")
    print("concurrent acknowledgments, duplicate-safe reconnect, pagination, clean staging and final hashes.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixture_host", type=Path)
    parser.add_argument("production_host", type=Path)
    args = parser.parse_args()
    verify(args.fixture_host.resolve(strict=True), args.production_host.resolve(strict=True))
