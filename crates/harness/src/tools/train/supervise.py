"""Runs one job of the training tools, and goes on when the session that started it ends.

Use: supervise.py <run folder>    works through job.json there and keeps state.json up to date
     supervise.py --check <home>  prints what this computer has, as JSON

Only the standard library is used, since this also installs the engines. The run folder holds:
  job.json    what to do, written by the harness      state.json  how it goes, written here
  log.txt     what the steps printed                  stop        made by the harness to end the run early
"""
import ctypes
import glob
import json
import os
import shutil
import subprocess
import sys
import time
import urllib.request

WINDOWS = os.name == "nt"
NO_WINDOW, NEW_GROUP, BREAKAWAY = 0x08000000, 0x00000200, 0x01000000
BEAT = 2.0
# The exit code of a step that saw the stop file and saved its work.
SAVED = 75


def now():
    return int(time.time() * 1000)


class Stopped(Exception):
    pass


class State:
    def __init__(self, folder):
        self.path = os.path.join(folder, "state.json")
        self.at = 0.0
        self.now = {"state": "starting", "step": "", "pid": os.getpid(), "started": now(), "updated": now()}
        self.write()

    def set(self, **changes):
        self.now.update(changes)
        self.write()

    def beat(self):
        if time.monotonic() - self.at > BEAT:
            self.write()

    def write(self):
        self.at = time.monotonic()
        self.now["updated"] = now()
        part = self.path + ".part"
        with open(part, "w", encoding="utf-8") as f:
            json.dump(self.now, f)
        # On Windows this fails while someone reads the old file.
        for wait in (0.05, 0.1, 0.2, 0.5, 1.0):
            try:
                return os.replace(part, self.path)
            except PermissionError:
                time.sleep(wait)


def lock(path):
    """Held until this process ends, in whatever way. None if another run holds it."""
    f = open(path, "a+b")
    try:
        if WINDOWS:
            import msvcrt

            f.seek(0)
            msvcrt.locking(f.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl

            fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return f
    except OSError:
        f.close()
        return None


def start(argv, out, env=None, cwd=None, leave=False):
    """Starts a program without a window. One that is to be left running gets out of this process's job, if it may."""
    options = {"stdin": subprocess.DEVNULL, "stdout": out, "stderr": subprocess.STDOUT, "env": env, "cwd": cwd}
    if not WINDOWS:
        return subprocess.Popen(argv, start_new_session=True, **options)
    flags = NO_WINDOW | NEW_GROUP
    if leave:
        try:
            return subprocess.Popen(argv, creationflags=flags | BREAKAWAY, **options)
        except OSError:
            pass
    return subprocess.Popen(argv, creationflags=flags, **options)


def kill(child):
    """Ends a program that this process started, with everything that one started."""
    if child.poll() is not None:
        return
    if WINDOWS:
        subprocess.run(["taskkill", "/T", "/F", "/PID", str(child.pid)], capture_output=True, creationflags=NO_WINDOW)
    else:
        import signal

        try:
            os.killpg(child.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
    child.wait()


def answers(url):
    try:
        direct = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        with direct.open(url, timeout=3) as r:
            return r.status == 200
    except Exception:
        return False


class Run:
    def __init__(self, folder):
        self.folder = folder
        self.state = State(folder)
        with open(os.path.join(folder, "job.json"), encoding="utf-8") as f:
            self.job = json.load(f)
        self.log = open(os.path.join(folder, "log.txt"), "ab", buffering=0)

    def say(self, text):
        self.log.write(f"\n== {text}\n".encode())

    def wants_stop(self):
        return os.path.exists(os.path.join(self.folder, "stop"))

    def step(self, step):
        self.state.set(state="running", step=step["say"])
        self.say(step["say"])
        for url, path in step.get("fetch", []):
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with urllib.request.urlopen(url, timeout=60) as r, open(path + ".part", "wb") as f:
                shutil.copyfileobj(r, f)
            os.replace(path + ".part", path)
        if not step.get("run"):
            return
        child = start(step["run"], self.log, {**os.environ, **step.get("env", {})}, self.folder)
        asked = None
        try:
            while child.poll() is None:
                self.state.beat()
                if asked is None and self.wants_stop():
                    asked = time.monotonic()
                    self.state.set(state="stopping")
                # A step that can save its work looks for the stop file itself, and gets the time to do so.
                if asked is not None and time.monotonic() - asked > self.job.get("grace", 0):
                    kill(child)
                time.sleep(0.25)
        finally:
            kill(child)
        if child.returncode == SAVED or (child.returncode and asked is not None):
            raise Stopped()
        if child.returncode:
            raise RuntimeError(f"{step['say']} ended with exit code {child.returncode}. {self.reason()}")

    def reason(self):
        """What the step itself said about its failure, or else the end of the log."""
        path = os.path.join(self.folder, "error.txt")
        if os.path.exists(path):
            with open(path, encoding="utf-8") as f:
                return f.read().strip()
        with open(os.path.join(self.folder, "log.txt"), "rb") as f:
            f.seek(max(0, os.path.getsize(f.name) - 1500))
            return "The log ends with:\n" + f.read().decode("utf-8", "replace").strip()

    def pause_model(self, model):
        """Unloads the local model, so that its graphics memory is free. Says whether it was running."""
        if not answers(model["ready"]):
            return False
        self.state.set(state="running", step="unloading the local model")
        self.say("unloading the local model")
        start(model["stop"], self.log).wait(120)
        end = time.monotonic() + 60
        while answers(model["ready"]):
            if time.monotonic() > end:
                raise RuntimeError("The local model still answers after its stop command, so nothing was started.")
            self.state.beat()
            time.sleep(0.5)
        time.sleep(self.job.get("settle", 3))
        return True

    def resume_model(self, model):
        self.state.set(step="loading the local model again")
        self.say("loading the local model again")
        with open(os.path.join(self.folder, "model.txt"), "ab") as out:
            start(model["start"], out, leave=True)
        end = time.monotonic() + model.get("patience", 600)
        while not answers(model["ready"]):
            if time.monotonic() > end:
                return "The local model did not come back. Start it by hand."
            self.state.beat()
            time.sleep(1)

    def work(self):
        for step in self.job["steps"]:
            if self.wants_stop():
                raise Stopped()
            self.step(step)
        # Some programs end without an error although they saved nothing.
        for path in self.job.get("expect", []):
            if not os.path.exists(os.path.join(self.folder, path)):
                raise RuntimeError(f"It ended without an error, but {path} is missing. {self.reason()}")

    def go(self):
        model, unloaded = self.job.get("pause"), False
        end = {"state": "done"}
        held = lock(self.job["lock"])
        if held is None:
            return self.state.set(state="failed", ended=now(), error="Another run is using the same graphics card or engine.")
        try:
            unloaded = bool(model) and self.pause_model(model)
            self.work()
        except Stopped:
            end = {"state": "stopped"}
        except Exception as e:
            end = {"state": "failed", "error": str(e)}
        if unloaded:
            try:
                trouble = self.resume_model(model)
            except Exception as e:
                trouble = f"The local model could not be started again: {e}"
            if trouble:
                end["error"] = f"{end.get('error', '')} {trouble}".strip()
        self.say(end["state"])
        self.state.set(ended=now(), step="", **end)


def memory():
    """All and free memory in bytes."""
    if not WINDOWS:
        size = os.sysconf("SC_PAGE_SIZE")
        free = os.sysconf("SC_AVPHYS_PAGES") if "SC_AVPHYS_PAGES" in os.sysconf_names else 0
        return size * os.sysconf("SC_PHYS_PAGES"), size * free

    class Status(ctypes.Structure):
        _fields_ = [("length", ctypes.c_ulong), ("load", ctypes.c_ulong)] + [
            (n, ctypes.c_ulonglong) for n in ("all", "free", "a", "b", "c", "d", "e")
        ]

    s = Status(length=ctypes.sizeof(Status))
    ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(s))
    return s.all, s.free


def check(home):
    found = {"python": sys.version.split()[0], "home": home}
    found["memory"], found["memory_free"] = memory()
    found["disk_free"] = shutil.disk_usage(home).free
    try:
        ask = ["nvidia-smi", "--query-gpu=name,memory.total,memory.free,driver_version", "--format=csv,noheader,nounits"]
        flags = {"creationflags": NO_WINDOW} if WINDOWS else {}
        out = subprocess.run(ask, capture_output=True, text=True, timeout=20, **flags).stdout
        found["gpus"] = [[p.strip() for p in line.split(",")] for line in out.splitlines() if line.count(",") >= 3]
    except (OSError, subprocess.TimeoutExpired):
        found["gpus"] = []
    found["engines"] = {}
    for engine in ("unsloth", "heretic"):
        env = os.path.join(home, "envs", engine)
        places = glob.glob(os.path.join(glob.escape(env), "Lib", "site-packages"))
        places += glob.glob(os.path.join(glob.escape(env), "lib", "python*", "site-packages"))
        kept = {}
        for info in (i for p in places for i in glob.glob(os.path.join(glob.escape(p), "*.dist-info"))):
            name, _, version = os.path.basename(info)[: -len(".dist-info")].partition("-")
            if name in ("torch", "unsloth", "transformers", "trl", "peft", "heretic_llm"):
                kept[name] = version
        found["engines"][engine] = kept
    print(json.dumps(found))


if __name__ == "__main__":
    if sys.argv[1] == "--check":
        check(sys.argv[2])
    else:
        if not WINDOWS:
            os.setsid()
        Run(os.path.abspath(sys.argv[1])).go()
