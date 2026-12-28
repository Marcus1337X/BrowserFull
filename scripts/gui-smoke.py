"""Exercise the packaged desktop in an isolated Windows Actions directory."""
import ctypes
from ctypes import wintypes
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import threading
import tempfile
import tomllib
import time

exe = Path(sys.argv[1]).resolve()
db = exe.parent / "data/browser.db"
assert os.environ.get("GITHUB_ACTIONS") == "true" and not db.exists()
user = ctypes.WinDLL("user32", use_last_error=True)
user.SetProcessDPIAware()
enum = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
windows = []
TOP = 40


@enum
def inspect(hwnd, _):
    pid = wintypes.DWORD()
    user.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
    if pid.value == gui.pid:
        title = ctypes.create_unicode_buffer(256)
        user.GetWindowTextW(hwnd, title, 256)
        if "就绪" in title.value:
            windows.append(hwnd)
    return True


def ready():
    user.EnumWindows(inspect, 0)
    return windows


def wait(test, seconds=8):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if test():
            return
        assert gui.poll() is None, "Window exited"
        time.sleep(.1)
    raise AssertionError(f"Timeout waiting for {test.__name__} at line {test.__code__.co_firstlineno}")


def click(x, y, right=False, target=None):
    target = target or hwnd
    cursor = wintypes.POINT(round(x * scale), round(y * scale))
    user.ClientToScreen(target, ctypes.byref(cursor))
    user.SetCursorPos(cursor.x, cursor.y)
    point = round(y * scale) << 16 | round(x * scale)
    for message, flags in [(0x200, 0), (0x204 if right else 0x201, 2 if right else 1),
                           (0x205 if right else 0x202, 0)]:
        assert user.PostMessageW(target, message, flags, point)
        # Keep press and release in the same UI update, even if the model refreshes.
        if message == 0x200:
            time.sleep(.08)
    time.sleep(.4)


def preview_window():
    found = []

    @enum
    def collect(handle, _):
        pid = wintypes.DWORD()
        user.GetWindowThreadProcessId(handle, ctypes.byref(pid))
        if pid.value == gui.pid and user.IsWindowVisible(handle):
            title = ctypes.create_unicode_buffer(128)
            user.GetWindowTextW(handle, title, 128)
            if title.value == "BrowserLite · 画面":
                found.append(wintypes.HWND(handle))
        return True

    user.EnumWindows(collect, 0)
    assert len(found) <= 1
    return found[0] if found else None


def window_bounds(handle):
    bounds = wintypes.RECT()
    assert user.GetWindowRect(handle, ctypes.byref(bounds))
    return bounds.left, bounds.top, bounds.right, bounds.bottom


def preview_read_only(ident):
    def evaluate(expression):
        result = tool("browserlite_debug", session=str(ident), method="Runtime.evaluate",
                      params={"expression": expression, "returnByValue": True})
        assert not result.get("isError"), result
        return json.loads(result["content"][0]["text"])["result"]["value"]

    gdi = ctypes.WinDLL("gdi32")
    user.GetDC.restype = wintypes.HDC
    gdi.GetPixel.argtypes = [wintypes.HDC, ctypes.c_int, ctypes.c_int]
    user.ReleaseDC.argtypes = [wintypes.HWND, wintypes.HDC]

    def pixel():
        dc = user.GetDC(hwnd)
        try:
            color = gdi.GetPixel(dc, round(mid*scale), round(height*scale/2))
            return (color & 255, (color >> 8) & 255)
        finally:
            user.ReleaseDC(hwnd, dc)

    assert evaluate("window.hits=0;document.addEventListener('pointerdown',()=>window.hits++);"
                    "document.body.style.background='red';true")
    click(80, row)
    click(first_tab + 90 + gap, TOP / 2)
    wait(lambda: pixel()[0]>200 and pixel()[1]<50, 15)
    for maximized in (False, True):
        if maximized:
            user.ShowWindow(hwnd, 3)
            wait(lambda: user.IsZoomed(hwnd))
            time.sleep(.5)
        before = window_bounds(hwnd)
        click(mid, height/2)
        click(mid, height/2, True)
        point = round(height*scale/2) << 16 | round(mid*scale)
        for _ in range(2):
            assert user.PostMessageW(hwnd, 0x201, 1, point)
            assert user.PostMessageW(hwnd, 0x202, 0, point)
        time.sleep(.5)
        assert not preview_window() and window_bounds(hwnd)==before
        assert bool(user.IsZoomed(hwnd)) == maximized
        assert evaluate("window.hits") == 0
    user.ShowWindow(hwnd, 9)
    wait(lambda: not user.IsZoomed(hwnd))
    time.sleep(5)
    assert evaluate("document.body.style.background='lime';true")
    wait(lambda: pixel()[1]>200 and pixel()[0]<50, 7)
    click(first_tab, TOP/2)
    print("Read-only preview updates after idle and ignores clicks without forwarding or zooming")


def preview_sample(ident):
    """Compare the same scripted input cadence on the same disposable VM."""
    import psutil
    from collections import Counter

    def evaluate(expression):
        r = tool("browserlite_debug", session=str(ident), method="Runtime.evaluate",
                 params={"expression": expression, "returnByValue": True})
        assert not r.get("isError"), r
        return json.loads(r["content"][0]["text"])["result"]["value"]

    assert evaluate("""document.body.innerHTML = Array.from({length:12},(_,i)=>
      '<label style="display:block;padding:14px">Field '+i+' <input id="f'+i+'"></label>').join('');
      document.body.style.background='#dfeffe';true""")
    click(80, row)
    time.sleep(1)

    def sample(label, fill):
        tracked = {}
        for p in psutil.process_iter(["pid","exe","cmdline"]):
            if p.info["exe"] and Path(p.info["exe"]).is_relative_to(exe.parent):
                role = next((s[7:] for s in p.info["cmdline"] or [] if s.startswith("--type=")), "main")
                if p.pid == gui.pid:
                    role = "gui"
                if p.pid == mcp.pid:
                    role = "mcp"
                tracked[p] = role
        assert "gui" in tracked.values() and "renderer" in tracked.values(), tracked.values()
        totals = Counter()
        def times():
            result = {}
            for p in tracked:
                try:
                    t = p.cpu_times()
                    result[p] = t.user + t.system
                except psutil.NoSuchProcess:
                    pass
            return result
        start = time.monotonic()
        prev = times()
        last = start
        peaks = []
        working, private, renderers = [], [], []
        for i in range(12):
            if fill:
                reply = tool("agent_browser_fill", session=str(ident), selector=f"#f{i}",
                             text=f"{label}-{i}")
                assert not reply.get("isError"), reply
            time.sleep(max(0, start + i + 1 - time.monotonic()))
            now = times()
            end = time.monotonic()
            delta = Counter()
            for p in now.keys() & prev.keys():
                delta[tracked[p]] += now[p] - prev[p]
            totals.update(delta)
            peaks.append(round(sum(delta.values())*50/(end-last),1))
            prev, last = now, end
            # Sample all live processes, including new site renderers. Keep
            # private committed bytes separate from shared working-set pages.
            rss = committed = count = 0
            for proc in psutil.process_iter(["exe", "cmdline", "memory_info"]):
                info = proc.info
                if not info["exe"] or not Path(info["exe"]).is_relative_to(exe.parent):
                    continue
                memory = info["memory_info"]
                if memory:
                    rss += memory.rss
                    committed += memory.private
                    count += int("--type=renderer" in (info["cmdline"] or []))
            working.append(rss / 2**20)
            private.append(committed / 2**20)
            renderers.append(count)
        print("MEM", os.environ["PREVIEW_SAMPLE"], label,
              "meanWS", round(sum(working)/len(working), 1), "peakWS", round(max(working), 1),
              "meanPrivate", round(sum(private)/len(private), 1),
              "peakRenderers", max(renderers), flush=True)
        print("CPU2", os.environ["PREVIEW_SAMPLE"], label,
              "avg",round(sum(totals.values())*50/(last-start),2),"peak",max(peaks),
              {k:round(v*50/(last-start),2) for k,v in totals.items()},flush=True)
        if fill:
            assert evaluate("document.querySelector('#f11').value")==label+"-11"

    sample("no-preview", True)
    click(first_tab + 90 + gap, 16)
    time.sleep(3)
    sample("preview", True)
    evaluate("document.activeElement.blur();window.scrollTo(0,0);true")
    time.sleep(5)
    sample("static", False)

    # Keep repainting a translucent layer while typing, similar to an animated
    # banner. The fixture is local and identical for both executables.
    assert evaluate("""(() => {
        const banner = document.createElement('div');
        banner.id = 'sample-banner';
        banner.style.cssText = 'position:fixed;top:0;right:0;width:50vw;height:70vh;' +
            'pointer-events:none;background:linear-gradient(45deg,#369,#fed);opacity:.6';
        document.body.append(banner);
        banner.animate([{transform:'translateX(0)'},{transform:'translateX(40%)'}],
                       {duration:1600,direction:'alternate',iterations:Infinity});
        return true;
    })()""")
    sample("animated-preview", True)
    assert evaluate("""(() => {
        const banner = document.querySelector('#sample-banner');
        const elapsed = banner.getAnimations()[0].currentTime;
        banner.remove();
        return elapsed > 5000;
    })()""")
    click(first_tab, 16)


def envs():
    with sqlite3.connect(db) as conn:
        return [(i, json.loads(c)) for i, c in conn.execute("SELECT id,cfg FROM env WHERE cfg IS NOT NULL")]


class Fixture(BaseHTTPRequestHandler):
    good = True
    analyzed = threading.Event()
    checks = 0
    collecting = threading.Event()
    resume = threading.Event()

    def do_GET(self):
        if self.path == "/analysis":
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            self.end_headers()
            self.wfile.write(b"""<!doctype html><title>Nebula</title>
                <p>Nebula. Nebula. Nebula. Nebula.</p>
                <p>Orbit. Orbit. Orbit.</p>
                <a href="https://unused.invalid/">Skip</a>
                <iframe hidden src="/hidden"></iframe>
                <div style="height:1500px"></div><script>
                onscroll=()=>{if(scrollY>200) fetch('/scrolled')};
                </script>""")
            return
        if self.path in ("/hidden", "/scrolled"):
            if self.path == "/scrolled":
                Fixture.analyzed.set()
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            self.end_headers()
            self.wfile.write(b"<p>Hidden. Hidden. Hidden. Hidden. Hidden. Hidden.</p>")
            return
        if self.path == "/profile":
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            self.end_headers()
            self.wfile.write(b"<!doctype html><title>GUI session</title>")
            return
        direct = self.path == "/exit-test"
        if not direct and self.path != f"http://127.0.0.1:{self.server.server_port}/exit-test":
            return self.send_error(403)
        if direct and not Fixture.resume.is_set():
            Fixture.collecting.set()
            Fixture.resume.wait(3)
        if not direct:
            Fixture.checks += 1
        self.send_response(200)
        self.end_headers()
        report = dict(ip="198.51.100.10", timezone="Europe/Berlin", country_code="DE") if direct else dict(
            ip="203.0.113.42" if self.good else "invalid", timezone="Asia/Tokyo", country_code="JP")
        self.wfile.write(json.dumps(report).encode())


def call(action, **args):
    return tool("browserlite", action=action, **args)


def tool(name, **args):
    msg = dict(jsonrpc="2.0", id=1, method="tools/call",
               params=dict(name=name, arguments=args))
    mcp.stdin.write(json.dumps(msg) + "\n")
    mcp.stdin.flush()
    return json.loads(mcp.stdout.readline())["result"]


with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server, tempfile.TemporaryDirectory() as sandbox:
    threading.Thread(target=server.serve_forever, daemon=True).start()
    os.environ["BROWSERLITE_TEST_PORT"] = str(server.server_port)
    codex_home = Path(sandbox) / "测试 Codex"
    codex_home.mkdir()
    config = codex_home / "config.toml"
    original = '[mcp_servers.other]\ncommand = "other"\n'
    config.write_text(original, encoding="utf8")
    gui = subprocess.Popen([exe, "--gui"], env=dict(os.environ, CODEX_HOME=str(codex_home)))
    try:
        wait(ready, 70)
        assert not envs()
        hwnd = wintypes.HWND(windows[0])
        if os.environ.get("PREVIEW_SAMPLE") != "prior":
            # Check the actual window icon, independently of Explorer's EXE icon.
            user.SendMessageW.restype = ctypes.c_ssize_t
            assert any(user.SendMessageW(hwnd, 0x007F, size, 0) for size in (0, 1, 2)), "WM_GETICON"
            print("BrowserLite window icon present")
        # Windows runners can start with the bottom/right edges off screen.
        sw, sh = user.GetSystemMetrics(0), user.GetSystemMetrics(1)
        assert user.SetWindowPos(hwnd, 0, 0, 0, min(sw, 1000), min(sh - 48, 760), 4)
        time.sleep(.5)
        rect = wintypes.RECT()
        assert user.GetClientRect(hwnd, ctypes.byref(rect))
        scale = user.GetDpiForWindow(hwnd)/96
        width, height = rect.right/scale, rect.bottom/scale
        bar = max(48, min(67, height*.0854))
        row = TOP + bar + 30
        mid = width/2
        print("Ready", width, height, scale)
        gap = max(8, min(26, (width - 788) / 4))
        first_tab = max(184, min(218, width * .2094)) + 45
        settings_x = first_tab + 3 * (90 + gap)
        prior = os.environ.get("PREVIEW_SAMPLE") == "prior"
        click(settings_x, TOP / 2)
        sub_bar = 0 if prior else 44
        command_y = TOP + sub_bar + bar + (height - TOP - sub_bar - 2 * bar) / 6 + 21.5
        previous = user.GetClipboardSequenceNumber()
        click(260, command_y)
        wait(lambda: user.GetClipboardSequenceNumber() != previous)
        assert config.read_text(encoding="utf8") == original
        clipboard = user.GetClipboardSequenceNumber()
        time.sleep(.6)
        click(width - 89, command_y)
        time.sleep(.6)
        wait(lambda: "BrowserLite" in config.read_text(encoding="utf8"))
        servers = tomllib.loads(config.read_text(encoding="utf8"))["mcp_servers"]
        assert servers["other"] == {"command":"other"}
        assert servers["BrowserLite"] == {"command":str(exe),"args":["--mcp"]}
        assert user.GetClipboardSequenceNumber() == clipboard
        print("Copy and one-click setup use separate controls")
        if not prior:
            # The configuration page must work before the first environment exists.
            click(152, TOP + 22)
            click(mid, TOP + 68 + 167)
            for key in "EXAMPLE":
                assert user.PostMessageW(hwnd, 0x100, ord(key), 1)
                assert user.PostMessageW(hwnd, 0x101, ord(key), 0xC0000001)
                time.sleep(.08)
            time.sleep(.5)
            click(width - 106, TOP + 68 + 166)

            def port_assigned():
                with sqlite3.connect(db) as conn:
                    assigned = conn.execute(
                        "SELECT origin,port FROM virtual_origins JOIN virtual_entry USING(env,origin) "
                        "WHERE env=0"
                    ).fetchone()
                    if assigned:
                        assert assigned[0] == "https://example" and 52000 <= assigned[1] <= 60999, assigned
                    return assigned

            wait(port_assigned)
            assert not envs()
            click(238, TOP + 22)
            click(mid, TOP + 44 + 47)
            def type_chars(value):
                for char in value:
                    assert user.PostMessageW(hwnd, 0x100, 0xe7, 1)
                    assert user.PostMessageW(hwnd, 0x102, ord(char), 1)
                    assert user.PostMessageW(hwnd, 0x101, 0xe7, 0xC0000001)
                    time.sleep(.04)
            type_chars(f"http://127.0.0.1:{server.server_port}/analysis")
            click(width - 180, TOP + 44 + 47)
            assert Fixture.analyzed.wait(35), "Analysis did not reach the scrolled page"
            def released():
                with sqlite3.connect(db) as conn:
                    return not conn.execute("SELECT 1 FROM env WHERE owner IS NOT NULL").fetchone()
            wait(released, 35)
            time.sleep(.8)
            assert not envs()
            with sqlite3.connect(db) as conn:
                for table in ("log", "events", "bodies"):
                    assert not conn.execute(f"SELECT 1 FROM {table}").fetchone(), table
            for i in range(2):
                click(47, TOP + 44 + 182 + 37 + 22 + 44*i)
            click(width-104, height-bar-35)
            for i, alias in enumerate(("Alpha", "Bravo")):
                click(mid + 80, height/2 - 135 + 81 + 50*i)
                type_chars(alias)
            click(mid+230, height/2+135-38)
            def saved_terms():
                with sqlite3.connect(db) as conn:
                    return conn.execute("SELECT original,replacement FROM keyword_rules ORDER BY original").fetchall()
            wait(saved_terms)
            assert saved_terms() == [("Nebula","Alpha"),("Orbit","Bravo")], saved_terms()
            print("Automatic scrolling, visible text, batch rules, log isolation and slot release passed")
            click(64, TOP + 22)
            previous = user.GetClipboardSequenceNumber()
            click(260, command_y)
            wait(lambda: user.GetClipboardSequenceNumber() != previous)
        click(first_tab, TOP / 2)
        click(90, height - bar * 1.5)
        assert Fixture.collecting.wait(40), "Browser never reached exit detection"
        try:
            assert not envs(), "New environment published before collection"
            with sqlite3.connect(db) as conn:
                assert conn.execute("SELECT owner FROM env WHERE owner IS NOT NULL").fetchall() == [(gui.pid,)]
        finally:
            Fixture.resume.set()
        wait(lambda: len(envs()) == 1, 35)
        ident, env = envs()[0]
        with sqlite3.connect(db) as conn:
            assert not conn.execute("SELECT 1 FROM log WHERE id=?", (ident,)).fetchone(), "Initial probe logged"
            assert not conn.execute("SELECT 1 FROM env WHERE owner IS NOT NULL").fetchone()
            report = json.loads(conn.execute("SELECT report FROM exit_info WHERE env=?", (ident,)).fetchone()[0])
            fields = report["observed"]
            for key in ("cores", "memory", "vendor", "renderer", "screen", "available", "userAgent", "platform"):
                assert fields.get(key), key
            assert fields["timezone"] == "Europe/Berlin" and fields["language"] == "de-DE", fields
        assert not (exe.parent / "data/profiles" / str(ident)).exists()
        print("Hidden while collecting, visible with hardware, graphics, system, screen and locale; slot released")
        time.sleep(.4)
        assert env["name"] == "环境 01" and env["seed"] and "region" not in env
        print("Empty start and create passed")
        click(80, row, True)
        click(122, row + 22)
        if prior:
            with sqlite3.connect(db) as conn:
                tall_editor = conn.execute(
                    "SELECT 1 FROM sqlite_master WHERE type='table' AND name='virtual_origins'"
                ).fetchone()
        else:
            tall_editor = False
        click(mid + 176, height/2 + (-45 if tall_editor else 25))
        click(mid + 165, height/2 + (194 if tall_editor else 119))
        wait(lambda: envs()[0][1]["seed"] != env["seed"])
        assert envs()[0][0] == ident
        with sqlite3.connect(db) as conn:
            assert conn.execute(
                "SELECT tool,json_extract(args,'$.action') FROM log WHERE id=?", (ident,)
            ).fetchall() == [("browserlite", "edit")]
        print("Right-click edit, seed refresh and stable ID passed")
        if not prior:
            # Reopen settings after creating the environment and enable it globally.
            click(settings_x, TOP / 2)
            click(152, TOP + 22)
            previous = user.GetClipboardSequenceNumber()
            click(width - 106, TOP + 68 + 218)
            wait(lambda: user.GetClipboardSequenceNumber() != previous)
            click(67, TOP + 68 + 98)
            def logging_disabled():
                with sqlite3.connect(db) as conn:
                    return conn.execute("SELECT EXISTS(SELECT 1 FROM logging_disabled)").fetchone()[0]

            assert not logging_disabled()
            log_y = TOP + 68 + 288 + 18 + 30
            click(67, log_y)
            wait(logging_disabled)
            click(67, log_y)
            wait(lambda: not logging_disabled())
            click(first_tab, TOP / 2)
        with subprocess.Popen([exe, "--mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              encoding="utf8") as mcp:
            if os.environ.get("PREVIEW_SAMPLE") != "prior":
                with sqlite3.connect(db) as conn:
                    port, = conn.execute(
                        "SELECT port FROM virtual_origins JOIN virtual_enabled USING(env) WHERE env=0"
                    ).fetchone()
                    conn.execute(
                        "INSERT INTO events(env,event,url,details) VALUES(?,?,?,?)",
                        (ident, "fixture", "https://example/a%2Fb", '{"link":"https://other.test/"}'),
                    )
                timeline = json.loads(call("timeline", id=ident, config={"event":"fixture"})["content"][0]["text"])
                exported = json.loads(call("events_export", id=ident, config={"event":"fixture"})["content"][0]["text"])
                entries = json.loads(Path(exported["file"]).read_text(encoding="utf8"))
                assert entries == timeline["entries"] and len(entries) == 1, entries
                assert entries[0]["url"] == f"http://127.0.0.1:{port}/a%2Fb"
                assert entries[0]["details"]["link"].startswith("http://127.0.0.1:")
                print("GUI switch, automatic origin allocation, timeline and event export passed")
            direct = json.loads(call("network_test", id=ident)["content"][0]["text"])["network"]
            assert direct["ip"] == "198.51.100.10" and direct["region"] == "DE"
            proxy = f"http://127.0.0.1:{server.server_port}"
            result = call("edit", id=ident, config={"proxy": proxy})
            assert not result.get("isError"), result
            assert envs()[0][1]["proxy"] == proxy
            after_edit = json.loads(result["content"][0]["text"])["state"]["environments"][0]
            measured = after_edit["network"]["observed"]
            assert measured["cores"] and measured["memory"] and measured["screen"]
            assert measured["timezone"] == "Asia/Tokyo" and measured["language"] == "ja-JP"
            saved_seed = after_edit["config"]["seed"]
            def gui_saved():
                with sqlite3.connect(db) as conn:
                    return conn.execute(
                        "SELECT count(*) FROM log WHERE id=? AND json_extract(args,'$.source')='GUI'",
                        (ident,)
                    ).fetchone()[0] == 2
            # Re-open the saved proxy, then force a failed save. The modal must
            # stay open to allow retry without retyping or overwriting the DB.
            click(80, row, True)
            click(122, row + 60)
            time.sleep(.65)
            Fixture.good = False
            previous = Fixture.checks
            click(mid + 166, height/2 + 194)
            wait(lambda: Fixture.checks > previous)
            time.sleep(1)
            assert envs()[0][1]["proxy"] == proxy
            Fixture.good = True
            previous = Fixture.checks
            click(mid + 166, height/2 + 194)
            wait(lambda: Fixture.checks > previous)
            wait(gui_saved, 40)
            assert envs()[0][1]["seed"] == saved_seed
            print("GUI requires a fresh proxy check on every save, retry passed")
            Fixture.good = False
            result = call("edit", id=ident, config={"proxy": proxy, "name": "invalid"})
            assert result.get("isError") and envs()[0][1]["name"] == env["name"]
            result = call("edit", id=ident, config={"proxy": "http://127.0.0.1:1"})
            assert result.get("isError") and envs()[0][1]["proxy"] == proxy
            report = json.loads(call("network_test", id=ident)["content"][0]["text"])["network"]
            assert report["ip"] == "203.0.113.42" and report["language"] == "ja-JP"
            assert report["timezone"] == "Asia/Tokyo" and report["region"] == "JP"
            assert report["observed"]["timezone"] == "Asia/Tokyo"
            assert report["observed"]["memory"] == measured["memory"]
            print("Verified proxy exit and rollback on invalid IP or unavailable proxy")
            assert not call("edit", id=ident, config={"proxy": None}).get("isError")
            restored = json.loads(call("network_test", id=ident)["content"][0]["text"])["network"]
            assert restored["region"] == "DE" and restored["ip"] == direct["ip"]
            assert restored["observed"]["timezone"] == "Europe/Berlin"
            assert restored["observed"]["language"] == "de-DE"
            assert envs()[0][1]["seed"] == saved_seed
            for key in ("cores", "memory", "screen", "platform", "userAgent"):
                assert restored["observed"][key] == measured[key], key
            print("Direct exit on creation and after clearing proxy passed")
            for i in range(9):
                assert not call("copy", id=ident, config={"name":str(i)}).get("isError")
            assert call("copy", id=ident).get("isError") and len(envs()) == 10
            for current, _ in envs():
                if current != ident:
                    assert not call("delete", id=current).get("isError")
            print("Ten-environment limit passed")
            opened = tool("agent_browser_open", session=str(ident), url="about:blank")
            assert not opened.get("isError"), opened

            def running():
                with sqlite3.connect(db) as conn:
                    return conn.execute(
                        "SELECT owner IS NOT NULL FROM env WHERE id=?", (ident,)
                    ).fetchone()[0]

            time.sleep(4.5)  # Let the GUI see the MCP-owned environment.
            before_stop = envs()
            assert running()
            click(80, row, True)
            click(122, row + 96)
            click(mid - 65, height/2 + 41)
            assert running()
            click(80, row, True)
            click(122, row + 96)
            click(mid + 65, height/2 + 41)
            wait(lambda: not running(), 15)
            assert envs() == before_stop
            assert not call("list").get("isError")
            print("Cancel and confirm stop preserve the environment and MCP connection")
            if os.environ.get("PREVIEW_SAMPLE") != "prior":
                click(settings_x, TOP / 2)
                click(152, TOP + 22)
                click(67, TOP + 68 + 98)
                click(first_tab, TOP / 2)

                def mapping_off():
                    with sqlite3.connect(db) as conn:
                        return not conn.execute("SELECT 1 FROM virtual_enabled").fetchone()

                wait(mapping_off)
                assert port_assigned()[1] == port
            # The same row now starts the profile without a confirmation.
            def gui_running():
                with sqlite3.connect(db) as conn:
                    return conn.execute(
                        "SELECT 1 FROM gui_session JOIN env USING(id) WHERE id=? AND owner=?",
                        (ident, gui.pid)
                    ).fetchone()

            time.sleep(.6)
            click(80, row, True)
            click(122, row + 96)
            wait(gui_running, 45)
            attached = tool("agent_browser_snapshot", session=str(ident))
            assert not attached.get("isError"), attached
            assert gui_running()
            # about:blank can omit deviceMemory. An incomplete observation must
            # leave the saved measurements intact until a secure page is open.
            blank = call("fingerprint_refresh", id=ident)
            if blank.get("isError"):
                print("Blank page:", blank["content"][0]["text"])
                assert "未取得完整系统和硬件信息" in blank["content"][0]["text"], blank
                with sqlite3.connect(db) as conn:
                    saved = conn.execute("SELECT report FROM exit_info WHERE env=?", (ident,)).fetchone()
                assert json.loads(saved[0])["observed"]["memory"] == measured["memory"]
            opened = tool("agent_browser_open", session=str(ident),
                          url=f"http://127.0.0.1:{server.server_port}/profile")
            assert not opened.get("isError"), opened
            refreshed = call("fingerprint_refresh", id=ident)
            assert not refreshed.get("isError"), refreshed
            actual = json.loads(refreshed["content"][0]["text"])["network"]["observed"]
            assert actual["memory"] == measured["memory"] and actual["cores"] == measured["cores"]
            print("GUI session measurements on loopback passed")
            if os.environ.get("PREVIEW_SAMPLE") != "prior":
                preview_read_only(ident)
            if os.environ.get("PREVIEW_SAMPLE"):
                preview_sample(ident)
            mcp.stdin.close()
            mcp.wait(timeout=12)
            assert gui_running()
            click(80, row, True)
            click(122, row + 96)
            click(mid + 65, height/2 + 41)
            wait(lambda: not running(), 15)
            assert not gui_running() and envs() == before_stop
            print("GUI start, MCP attach, disconnect and stop passed")
        time.sleep(4.5)  # Wait for the next background environment snapshot.
        click(80, row, True)
        click(122, row + 134)
        click(mid + 65, height/2 + 41)
        wait(lambda: not envs())
        if not prior:
            assert port_assigned()[1] == port
        print("Confirm removal and empty list passed")

        def caption_button(from_right):
            assert user.GetClientRect(hwnd, ctypes.byref(rect))
            click(rect.right / scale - (from_right + .5) * 46, TOP / 2)

        caption_button(1)
        wait(lambda: user.IsZoomed(hwnd))
        caption_button(1)
        wait(lambda: not user.IsZoomed(hwnd))
        caption_button(2)
        wait(lambda: user.IsIconic(hwnd))
        user.ShowWindow(hwnd, 9)  # SW_RESTORE
        wait(lambda: not user.IsIconic(hwnd))
        caption_button(0)
        assert gui.wait(timeout=10) == 0
        print("Maximize, restore, minimize and close passed")
    finally:
        if gui.poll() is None:
            if windows:
                user.PostMessageW(wintypes.HWND(windows[0]), 0x10, 0, 0)
            else:
                gui.terminate()
        gui.wait(timeout=10)
        server.shutdown()
    assert gui.returncode == 0
