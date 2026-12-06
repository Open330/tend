"""Two isolated local hosts for Fleet integration tests."""
import json
import os
import socket
import subprocess
import time

def wait_for(predicate, description, seconds=20):
    limit = time.monotonic() + seconds
    while time.monotonic() < limit:
        try:
            if value := predicate():
                return value
        except (OSError, ValueError):
            pass
        time.sleep(0.1)
    raise AssertionError(f"Timed out waiting for {description}")


def stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)


def executable(path, text):
    path.write_text(text)
    path.chmod(0o700)


class Host:
    def __init__(self, root, tend, tendd):
        self.tendd = tendd
        root.mkdir()
        self.root = root
        self.sock = root / "d.sock"
        self.bin = root / "bin"
        self.bin.mkdir()
        self.config = root / "config.toml"
        self.env = {k: v for k, v in os.environ.items()
                    if not k.startswith(("TEND_", "TMUX", "RMUX", "GIT_", "CLAUDE_", "CODEX_", "COPILOT_", "AAS_"))}
        for key, name in (("XDG_CONFIG_HOME", "config"), ("XDG_DATA_HOME", "data"),
                          ("XDG_RUNTIME_DIR", "runtime"), ("XDG_STATE_HOME", "state"),
                          ("XDG_CACHE_HOME", "cache"), ("TMUX_TMPDIR", "tmux")):
            folder = root / name
            folder.mkdir(mode=0o700)
            self.env[key] = str(folder)
        self.env.update(HOME=str(root), SHELL="/bin/sh", PATH=str(self.bin) + os.pathsep + self.env["PATH"],
                        GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL="/dev/null",
                        TEND_SOCKET=str(self.sock), TEND_CLI=str(tend),
                        TEND_HOST="tmux", TEND_HOSTS="tmux", TEND_CONFIG=str(self.config),
                        TEND_TMUX_SOCKET=str(root / f"tmux/tmux-{os.getuid()}/finish"))
        self.mux = ["tmux", "-L", "finish", "-f", "/dev/null"]
        self.process = None

    def start(self, config, *args):
        self.config.write_text(config)
        subprocess.run(self.mux + ["new-session", "-d", "-s", "fixture", "sleep 300"],
                       env=self.env, check=True, timeout=10)
        self.start_daemon(*args)

    def start_daemon(self, *args):
        with (self.root / "daemon.log").open("a") as log:
            self.process = subprocess.Popen([self.tendd, "--socket", self.sock, *args],
                                            env=self.env, stdout=log, stderr=log)
        self.protocol = wait_for(lambda: self.ipc("hello", protocol=6).get("protocol"), "tendd")

    def ipc(self, kind, protocol=None, expected=True, **body):
        message = dict(body, protocol=protocol or self.protocol, kind=kind)
        with socket.socket(socket.AF_UNIX) as stream:
            stream.settimeout(10)
            stream.connect(str(self.sock))
            stream.sendall(json.dumps(message).encode() + b"\n")
            answer = json.loads(stream.makefile().readline())
        assert answer["ok"] == expected, answer
        return answer

    def tmux(self, *args):
        return subprocess.check_output(self.mux + list(args), env=self.env, text=True, timeout=10).strip()

    def close(self):
        if self.process:
            stop(self.process)
        subprocess.run(self.mux + ["kill-server"], env=self.env, capture_output=True, timeout=10)
