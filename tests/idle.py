"""Measure the packaged macOS manager in a disposable home, with no profiles."""
import argparse
import ctypes as c
import os
from pathlib import Path
import subprocess
import tempfile
import time


# RUSAGE_INFO_V0 from the macOS SDK's sys/resource.h
class Usage(c.Structure):
    _fields_ = [("uuid", c.c_uint8 * 16)] + [
        (field, c.c_uint64) for field in (
            "user", "system", "idle_wakeups", "interrupts", "pageins",
            "wired", "resident", "footprint", "start", "exit"
        )
    ]


def sample(pid):
    usage = Usage()
    if lib.proc_pid_rusage(pid, 0, c.byref(usage)) != 0:
        raise RuntimeError("Cannot sample the manager process")
    return time.monotonic_ns(), usage


def cpu(first, last):
    start, a = first
    end, b = last
    ticks = (b.user - a.user) + (b.system - a.system)
    return 100 * ticks * timebase[0] / timebase[1] / (end - start)


def measure(app, seconds):
    binary = app.resolve() / "Contents/MacOS/profile-harbor"
    with tempfile.TemporaryDirectory(prefix="harbor-idle-") as home:
        env = dict(os.environ, HOME=home, CFFIXED_USER_HOME=home)
        lock = Path(home) / "Library/Application Support/dev.provencejake.profileharbor/manager.lock"
        with subprocess.Popen([binary], env=env) as child:
            try:
                deadline = time.monotonic() + 10
                while not lock.exists():
                    if child.poll() is not None or time.monotonic() >= deadline:
                        raise RuntimeError("Manager did not start in the isolated home")
                    time.sleep(0.05)
                time.sleep(4)  # Exclude startup and the first page load.
                start = previous = sample(child.pid)
                peak = 0.0
                for _ in range(seconds):
                    time.sleep(1)
                    current = sample(child.pid)
                    peak = max(peak, cpu(previous, current))
                    previous = current
                before, after = start[1], current[1]
                print(f"{app} ({seconds}s, manager only, no profiles) "
                      f"mean CPU {cpu(start, current):.4f}% | peak 1s {peak:.4f}% | "
                      f"RSS {after.resident / 2**20:.2f} MiB | footprint {after.footprint / 2**20:.2f} MiB | "
                      f"idle wakeups {after.idle_wakeups - before.idle_wakeups} | "
                      f"interrupt wakeups {after.interrupts - before.interrupts}", flush=True)
            finally:
                if child.poll() is None:
                    child.terminate()
                    try:
                        child.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        child.kill()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("app", type=Path, nargs="*", default=[Path("dist/Profile Harbor.app")])
    parser.add_argument("--seconds", type=int, default=30)
    args = parser.parse_args()
    if args.seconds < 1:
        parser.error("--seconds must be positive")
    lib = c.CDLL("/usr/lib/libproc.dylib")
    timebase = (c.c_uint32 * 2)()
    if c.CDLL("/usr/lib/libSystem.B.dylib").mach_timebase_info(c.byref(timebase)) != 0:
        raise RuntimeError("Cannot determine the CPU timebase")
    for candidate in args.app:
        measure(candidate, args.seconds)
