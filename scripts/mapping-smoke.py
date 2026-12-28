"""Exercise URL mapping through the packaged BrowserFull MCP tool boundary."""
import atexit
import base64
import http.server
import json
import os
from pathlib import Path
import hashlib
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import parse_qs, quote

exe = Path(sys.argv[1]).resolve()
data = exe.parent / "data"
db = data / "browser.db"
assert os.environ.get("GITHUB_ACTIONS") == "true", "run this smoke test on GitHub Actions"
assert not db.exists(), f"Expected an isolated packaged app directory: {db}"

observed = []
second_origin = None


class Site(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def reply(self, status, body, content_type="text/html; charset=utf-8", headers=()):
        raw = body.encode("utf-8") if isinstance(body, str) else body
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(raw)))
        self.send_header("Connection", "close")
        for key, value in headers:
            self.send_header(key, value)
        self.end_headers()
        self.wfile.write(raw)

    def do_GET(self):
        observed.append((self.path, dict(self.headers), b""))
        if self.path.startswith("/exit-test"):
            self.reply(200, b'{"ip":"203.0.113.42","country_code":"JP","timezone":"Asia/Tokyo"}',
                       "application/json")
        elif self.path == "/start":
            self.reply(302, "", headers=(
                ("Location", "/final"),
                ("Set-Cookie", "sid=mapping-test; Domain=shop.localhost; Path=/; HttpOnly; SameSite=Lax"),
                ("Set-Cookie", "host_only=1; Path=/; HttpOnly"),
            ))
        elif self.path.partition("?")[0] == "/final":
            html = f"""<!doctype html><title>MappingFinal</title>
                <a id="cross" href="{second_origin}/next">cross origin</a>
                <a href="/final?appeal=SupportingWikipedia&id=org.wikipedia">query</a>
                <a href="https://a.shop.localhost/secure">secure</a>
                <form id="submit" method="post" action="/echo">
                <input name="payload" value='{{"next":"{second_origin}/body-next"}}'>
                </form>"""
            self.reply(200, html)
        elif self.path.startswith("/next") or self.path.startswith("/body-next"):
            self.reply(200, "<title>MappingNext</title><p>fixture arrived</p>")
        elif self.path.startswith("/echo"):
            body = json.dumps({"next": f"{second_origin}/body-next",
                               "nested": json.dumps({"url": f"{second_origin}/nested"})})
            self.reply(200, body, "application/json")
        else:
            self.reply(404, "missing")

    def do_POST(self):
        size = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(size)
        observed.append((self.path, dict(self.headers), body))
        if self.path.startswith("/echo"):
            self.reply(200, json.dumps({"next": f"{second_origin}/body-next",
                                        "nested": json.dumps({"url": f"{second_origin}/nested"})}),
                       "application/json")
        else:
            self.reply(404, "missing")

    def log_message(self, *_):
        pass


class Server(http.server.ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __exit__(self, *exc):
        self.shutdown()
        self.server_close()


def free_virtual_port(used=()):
    import random
    candidates = list(range(52000, 61000))
    random.shuffle(candidates)
    for port in candidates:
        if port in range(54321, 54324) or port in (55000, 55555, 60000):
            continue
        if port in used:
            continue
        try:
            with socket.socket() as probe:
                probe.bind(("127.0.0.1", port))
            return port
        except OSError:
            continue
    raise AssertionError("No available virtual port in the configured range")


def json_text(result):
    for item in result.get("content", []):
        if item.get("type") == "text":
            try:
                return json.loads(item["text"])
            except (TypeError, ValueError):
                pass
    return None


def json_objects(value):
    if isinstance(value, dict):
        yield value
        for item in value.values():
            yield from json_objects(item)
    elif isinstance(value, list):
        for item in value:
            yield from json_objects(item)


with Server(("127.0.0.1", 0), Site) as first, Server(("127.0.0.1", 0), Site) as second:
    threading.Thread(target=first.serve_forever, daemon=True).start()
    threading.Thread(target=second.serve_forever, daemon=True).start()
    first_origin = f"http://a.shop.localhost:{first.server_port}"
    second_origin = f"http://b.shop.localhost:{second.server_port}"
    env = dict(os.environ, BROWSERFULL_TEST_PORT=str(first.server_port))
    with tempfile.TemporaryDirectory(prefix="browserfull-mapping-") as temporary:
        mcp = subprocess.Popen([exe, "--mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                               stderr=subprocess.DEVNULL, encoding="utf-8", env=env)
        request_id = [0]
        session = None

        def rpc(method, params):
            request_id[0] += 1
            mcp.stdin.write(json.dumps({
                "jsonrpc": "2.0", "id": request_id[0], "method": method,
                "params": params,
            }) + "\n")
            mcp.stdin.flush()
            line = mcp.stdout.readline()
            assert line, f"MCP closed while calling {method}"
            response = json.loads(line)
            assert response.get("id") == request_id[0] and "result" in response, response
            return response["result"]

        def call(name, /, **arguments):
            return rpc("tools/call", {"name": name, "arguments": arguments})

        def tools():
            result = {}
            params = {}
            while True:
                page = rpc("tools/list", params)
                result.update((item["name"], item) for item in page["tools"])
                if "nextCursor" not in page:
                    return result
                params = {"cursor": page["nextCursor"]}

        def cleanup():
            if mcp.poll() is not None:
                return
            if session:
                try:
                    call("agent_browser_close", session=session)
                except (BrokenPipeError, OSError, ValueError):
                    pass
            try:
                mcp.stdin.close()
                mcp.wait(timeout=12)
            except subprocess.TimeoutExpired:
                mcp.terminate()
                mcp.wait(timeout=4)

        atexit.register(cleanup)

        created = json_text(call("browserfull", action="create", config={"capture": True}))
        assert isinstance(created, dict) and created.get("id"), created
        session = str(created["id"])
        pictures = {"agent_browser_screenshot", "agent_browser_diff_screenshot"}
        listed = tools()
        assert pictures <= listed.keys()
        for name in ("agent_browser_open", "agent_browser_tab_new"):
            props = listed[name]["inputSchema"]["properties"]
            assert "allowedDomains" not in props and "url" in props, name
            description = props["url"].get("description", "").lower()
            assert not any(t in description for t in ("mapping", "virtual", "52000", "60999")), name
        assert "allowedDomains" in listed["agent_browser_read"]["inputSchema"]["properties"]
        with sqlite3.connect(db) as conn:
            conn.execute("INSERT INTO screenshots_disabled VALUES(1)")
        visible = tools()
        assert pictures.isdisjoint(visible) and "agent_browser_snapshot" in visible
        assert "screenshot" not in visible["agent_browser_diff_url"]["inputSchema"]["properties"]
        for tool, args in [
            ("agent_browser_screenshot", {}),
            ("agent_browser_diff_screenshot", {"baseline": "unused.png"}),
            ("agent_browser_diff_url", {"url1": first_origin, "url2": second_origin, "screenshot": True}),
            ("agent_browser_batch", {"commands": [["screenshot"]]}),
            ("agent_browser_batch", {"commands": [["diff", "screenshot", "unused.png"]]}),
            ("agent_browser_batch", {"commands": [["diff", "url", first_origin, second_origin, "--screenshot"]]}),
        ]:
            denied = call(tool, session=session, **args)
            assert denied.get("isError") and "截图工具已禁用" in str(denied), denied
        with sqlite3.connect(db) as conn:
            conn.execute("DELETE FROM screenshots_disabled")
        assert pictures <= tools().keys()
        virtual_port = free_virtual_port()
        alias = f"http://127.0.0.1:{virtual_port}/start"
        with sqlite3.connect(db) as conn:
            tables = {row[0] for row in conn.execute(
                "SELECT name FROM sqlite_master WHERE type='table'")}
            assert {"virtual_origins", "virtual_enabled"} <= tables, tables
            conn.execute("INSERT INTO virtual_origins(env,origin,port) VALUES(?,?,?)",
                         (0, first_origin, virtual_port))
            conn.execute("INSERT INTO virtual_enabled(env) VALUES(0)")

        # Managed persistent profiles reject Chromium launch-time containment.
        # Exercise per-call denials separately before they reach the browser.
        opened = call("agent_browser_open", session=session, url=alias)
        assert not opened.get("isError"), opened
        assert any(path == "/start" for path, _, _ in observed), observed
        assert any(path == "/final" for path, _, _ in observed), observed

        def check_keywords():
            snap = call("agent_browser_snapshot", session=session, includeUrls=True)
            text = json.dumps(snap, ensure_ascii=False)
            assert "星云链接" in text and "cross origin" not in text, snap
            assert "agent-browser install" not in text and "warning: Chrome " not in text, snap
            assert "Supporting" in text and "wikipedia" not in text.lower(), snap
            variants = call("agent_browser_eval", session=session,
                            script="'preCROSS ORIGINs / Cross Origin / cross origincross origin'")
            masked = json.dumps(variants, ensure_ascii=False)
            assert "pre星云链接s / 星云链接 / 星云链接星云链接" in masked, variants
            assert "cross origin" not in masked.lower(), variants
            wait = call("agent_browser_wait_for_text", session=session, text="星云链接")
            assert not wait.get("isError"), wait
            real = call("agent_browser_eval", session=session,
                        script="document.querySelector('#cross').textContent === 'cross origin'")
            assert json_text(real) is True, real

        with sqlite3.connect(db) as conn:
            conn.execute("INSERT INTO keyword_rules(original,replacement) VALUES('CROSS ORIGIN','星云链接'),('wikipedia','百科星球')")
            conn.execute("INSERT INTO keyword_settings VALUES(1)")
            conn.execute("INSERT INTO logging_disabled VALUES(1)")
            history = conn.execute("SELECT seq FROM log ORDER BY seq").fetchall()
            calls = conn.execute("SELECT seq FROM events WHERE session IS NULL ORDER BY seq").fetchall()
        check_keywords()
        with sqlite3.connect(db) as conn:
            assert conn.execute("SELECT seq FROM log ORDER BY seq").fetchall() == history
            assert conn.execute("SELECT seq FROM events WHERE session IS NULL ORDER BY seq").fetchall() == calls
            conn.execute("DELETE FROM logging_disabled")
        check_keywords()
        with sqlite3.connect(db) as conn:
            assert conn.execute("SELECT count(*) FROM log").fetchone()[0] > len(history)
            assert conn.execute("SELECT count(*) FROM events WHERE session IS NULL").fetchone()[0] > len(calls)
            conn.execute("DELETE FROM keyword_settings")
        snap = call("agent_browser_snapshot", session=session)
        assert "cross origin" in str(snap), snap

        current = call("agent_browser_get_url", session=session)
        assert not current.get("isError"), current
        current_text = json.dumps(current, ensure_ascii=False)
        assert "127.0.0.1:" in current_text and first_origin not in current_text, current

        # The actual host is obtained inside the fixture, never in an MCP argument.
        probe_marker = f"mapping-probe-{time.time_ns()}"
        probe_result = call("agent_browser_eval", session=session, script=f"""(() => {{
            const h = location.hostname, u = location.href;
            return {{marker:{json.dumps(probe_marker)}, hostname:h, url:u, path:u, file:h,
                message:"请求失败（"+h+"）", dynamic:{{[h]:"key"}}, other:"ftp://"+h+":2121/pub",
                form:new URLSearchParams([[h,u]]).toString(),
                nested:JSON.stringify({{url:u}}), adjacent:u+","+u,
                redirect:u+"?next="+encodeURIComponent(u)+"#"+h}};
        }})()""")
        assert not probe_result.get("isError"), probe_result
        assert "a.shop.localhost" not in json.dumps(probe_result), "real host in MCP response"
        probe = json_text(probe_result)
        assert isinstance(probe, dict), probe_result["content"]
        mapped_url = alias.replace("/start", "/final")
        host = probe["hostname"]
        assert host.endswith(".invalid") and probe["file"] == host
        assert probe["url"] == mapped_url == probe["path"]
        assert probe["dynamic"] == {host: "key"}
        assert parse_qs(probe["form"]) == {host: [mapped_url]}
        assert json.loads(probe["nested"]) == {"url": mapped_url}
        assert probe["adjacent"] == mapped_url + "," + mapped_url
        assert probe["message"] == f"请求失败（{host}）"
        assert probe["other"] == f"ftp://{host}:2121/pub"
        assert probe["redirect"] == mapped_url+"?next="+quote(mapped_url, safe="")+"#"+host

        def check_probe(value):
            matches = [obj for obj in json_objects(value) if obj.get("marker") == probe_marker]
            assert matches and all(obj == probe for obj in matches), matches
            assert "a.shop.localhost" not in json.dumps(value), "real host in tool response"

        check_probe(probe_result["structuredContent"])
        failure = call("agent_browser_eval", session=session,
                       script='(()=>{throw Error("来源："+location.hostname+"，请求失败")})()')
        assert failure.get("isError") and "a.shop.localhost" not in str(failure), failure
        assert host in str(failure["content"]) and host in str(failure["structuredContent"]), failure

        markup = call("agent_browser_get_html", session=session, selector="body")
        markup_text = json.dumps(markup, ensure_ascii=False)
        assert second_origin not in markup_text and "127.0.0.1:" in markup_text, markup
        with sqlite3.connect(db) as conn:
            second_row = conn.execute(
                "SELECT port FROM virtual_origins WHERE env=? AND origin=?",
                (int(session), second_origin),
            ).fetchone()
            assert second_row, "Reading the cross-origin link did not register its source"
            secure_port, = conn.execute(
                "SELECT port FROM virtual_origins WHERE env=? AND origin='https://a.shop.localhost'",
                (int(session),),
            ).fetchone()
            used_ports = {row[0] for row in conn.execute(
                "SELECT port FROM virtual_origins")}
        second_alias = f"http://127.0.0.1:{second_row[0]}/next"
        unknown_port = free_virtual_port(used_ports)
        opened_next = call("agent_browser_open", session=session, url=second_alias)
        assert not opened_next.get("isError"), opened_next
        sent = next(headers.get("Cookie", "") for path, headers, _ in observed if path == "/next")
        assert "sid=mapping-test" in sent and "host_only=" not in sent, sent

        header_set = call("agent_browser_set_headers", session=session,
                          headers={"Referer": alias + "?from=fixture"})
        assert not header_set.get("isError"), header_set
        assert not call("agent_browser_open", session=session, url=alias).get("isError")
        assert any(path == "/start" and first_origin in headers.get("Referer", "")
                   for path, headers, _ in observed), observed

        bad_allowlist = call("agent_browser_open", session=session, url=alias,
                             allowedDomains=["127.0.0.1"])
        assert bad_allowlist.get("isError") and "目标域名未获允许" in str(bad_allowlist), bad_allowlist
        assert first_origin not in str(bad_allowlist), bad_allowlist
        unknown = call("agent_browser_open", session=session,
                       url=f"http://127.0.0.1:{unknown_port}/next")
        assert unknown.get("isError"), unknown
        wrong_protocol = call("agent_browser_open", session=session,
                              url=alias.replace("http:", "ws:"))
        assert wrong_protocol.get("isError"), wrong_protocol

        cookies = call("agent_browser_cookies_get", session=session)
        cookie_text = json.dumps(cookies, ensure_ascii=False)
        assert "sid" in cookie_text and "httponly" in cookie_text.lower(), cookies
        cookie_items = [item for item in json_objects(cookies) if item.get("name") == "sid"]
        assert cookie_items and any(item.get("httpOnly") is True for item in cookie_items), cookies
        assert any(item.get("domain") and "localhost" not in item["domain"].lower()
                   for item in cookie_items), cookies
        assert "localhost" not in cookie_text.lower(), cookies
        parent = cookie_items[0]["domain"]
        assert parent.startswith(".") and parent.endswith(".invalid"), parent
        secure_url = f"http://127.0.0.1:{secure_port}/secure"
        result = call("agent_browser_cookies_set", session=session, name="secure_only", value="1",
                      url=secure_url, httpOnly=True, secure=True, sameSite="Strict")
        assert not result.get("isError"), result
        secure = json_text(call("browserfull_debug", method="Network.getCookies", session=session,
                                params={"urls": [secure_url]}))
        item = next(c for c in secure["cookies"] if c["name"] == "secure_only")
        assert item["secure"] and item["httpOnly"] and item["sameSite"] == "Strict", item
        assert item["domain"].endswith(parent) and not item["domain"].startswith("."), item
        cookie_file = Path(temporary) / "cookie.json"
        cookie_file.write_text(json.dumps([dict(item, name="from_file", value="fixture")]), encoding="utf8")
        imported = call("agent_browser_cookies_set_curl", session=session, file=str(cookie_file))
        assert not imported.get("isError"), imported
        restored = json_text(call("browserfull_debug", method="Network.getCookies", session=session,
                                  params={"urls": [secure_url]}))
        loaded = next(c for c in restored["cookies"] if c["name"] == "from_file")
        for key in ("domain", "secure", "httpOnly", "sameSite", "path", "session"):
            assert loaded[key] == item[key], (key, loaded)
        result = call("agent_browser_cookies_set", session=session, name="roundtrip", value="1",
                      domain=parent, path="/", httpOnly=True)
        assert not result.get("isError"), result
        assert any("sid=mapping-test" in headers.get("Cookie", "")
                   for _, headers, _ in observed), observed

        assert not call("browserfull", action="record_start", id=int(session)).get("isError")
        har = Path(temporary) / "mapping.har"
        assert not call("agent_browser_network_har_start", session=session).get("isError")
        assert not call("agent_browser_open", session=session, url=alias).get("isError")
        assert "roundtrip=1" in next(h.get("Cookie", "") for p, h, _ in reversed(observed)
                                     if p == "/final")
        form = call("agent_browser_eval", session=session, script="""(async () => {
            const f = document.querySelector('#submit');
            const r = await fetch(f.action, {method:'POST', body:new URLSearchParams(new FormData(f))});
            return (await r.json()).next;
        })()""")
        assert not form.get("isError") and second_alias.replace("/next", "/body-next") in str(form), form
        assert any(path == "/echo" for path, _, _ in observed), observed
        # Wait for the recorder to drain the loadingFinished event after the page consumed the response.
        deadline = time.monotonic() + 12
        while time.monotonic() < deadline:
            records = json_text(call("browserfull", action="bodies", id=int(session), url="/echo"))
            if any(row["kind"] == "response" and row["complete"] for row in records["entries"]):
                break
            time.sleep(.2)

        stopped_har = call("agent_browser_network_har_stop", session=session, path=str(har))
        assert not stopped_har.get("isError"), stopped_har
        assert har.is_file(), stopped_har
        entries = json.loads(har.read_text(encoding="utf-8"))["log"]["entries"]
        assert any(e["response"]["status"] == 302 for e in entries)
        for entry in entries:
            url = entry["request"]["url"]
            content = entry["response"]["content"]
            if content["mimeType"].startswith("text/html"):
                # Raw HTML bodies pass through unchanged. DOM tool output above
                # is independently masked, including the same cross-site link.
                html = content.pop("text", "")
                if url.endswith("/final"):
                    assert second_origin in html, html[:200]
            if url.endswith("/echo"):
                payload = content["text"]
                if content.get("encoding") == "base64":
                    payload = base64.b64decode(payload).decode()
                assert json.loads(payload)["next"] == second_alias.replace("/next", "/body-next")
                request = parse_qs(entry["request"]["postData"]["text"])
                assert json.loads(request["payload"][0])["next"] == second_alias.replace("/next", "/body-next")
            for section, value in entry.items():
                text = json.dumps(value)
                assert first_origin not in text and second_origin not in text, (section, text[:1600])
        assert any(e["request"]["url"] == alias for e in entries)
        assert any(e["request"]["url"].endswith("/echo") for e in entries)

        assert not call("browserfull", action="record_stop", id=int(session)).get("isError")
        log = call("browserfull", action="log", id=int(session))
        check_probe(json_text(log))
        timeline = json_text(call("browserfull", action="timeline", id=int(session)))
        assert isinstance(timeline, dict) and timeline.get("entries"), timeline
        check_probe(timeline)
        assert first_origin not in json.dumps(timeline, ensure_ascii=False), timeline
        assert second_origin not in json.dumps(timeline, ensure_ascii=False), timeline
        event_export = json_text(call("browserfull", action="events_export", id=int(session)))
        events = json.loads(Path(event_export["file"]).read_text(encoding="utf8"))
        assert len(events) == event_export["count"]
        check_probe(events)
        assert any(event["url"] == alias and event["status"] == 302 for event in events)
        assert not any(first_origin in str(e) or second_origin in str(e) for e in events)

        bodies = json_text(call("browserfull", action="bodies", id=int(session)))
        assert isinstance(bodies, dict), bodies
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            bodies = json_text(call("browserfull", action="bodies", id=int(session)))
            records = [row for row in bodies.get("entries", [])
                       if row.get("url", "").endswith("/echo") and row.get("complete")]
            if {row.get("kind") for row in records} >= {"request", "response"}:
                break
            time.sleep(.2)
        assert {row.get("kind") for row in records} >= {"request", "response"}, bodies
        request_row = next(row for row in records if row["kind"] == "request")
        response_row = next(row for row in records if row["kind"] == "response")
        matching = json_text(call("browserfull", action="bodies", id=int(session), url=response_row["url"]))
        assert response_row in matching["entries"]
        request_body = json_text(call("browserfull", action="body", id=int(session),
                                      seq=request_row["seq"]))
        assert isinstance(request_body, dict) and request_body.get("complete"), request_body
        form = parse_qs(base64.b64decode(request_body["base64"]).decode("utf-8"))
        assert second_origin not in json.dumps(form), form
        assert "127.0.0.1:" in json.dumps(form), form
        body = json_text(call("browserfull", action="body", id=int(session),
                              seq=response_row["seq"]))
        assert isinstance(body, dict) and body.get("complete"), body
        decoded = base64.b64decode(body["base64"]).decode("utf-8")
        assert second_origin not in decoded and "127.0.0.1:" in decoded, decoded
        body_export = json_text(call("browserfull", action="body_export", id=int(session),
                                     seq=response_row["seq"], config={"pretty": False}))
        assert isinstance(body_export, dict), body_export
        export_path = Path(body_export["path"])
        exported = export_path.read_text(encoding="utf-8")
        assert exported == decoded, exported
        assert hashlib.sha256(exported.encode()).hexdigest() == body["sha256"] == body_export["sha256"]

        print("virtual URL restoration, redirect, new-origin allocation, allowlist, Cookie, HAR, event and body export passed")
        assert not call("agent_browser_close", session=session).get("isError")
        assert not call("browserfull", action="clear_records", id=int(session)).get("isError")
        # A newly created (not copied) environment must accept the same global
        # entry but cannot resolve another environment's discovered port.
        session = str(json_text(call("browserfull", action="create"))["id"])
        with sqlite3.connect(db) as conn:
            conn.execute("INSERT INTO keyword_settings VALUES(1)")
        private = call("agent_browser_open", session=session, url=second_alias)
        assert private.get("isError") and "虚拟入口不存在" in str(private), private
        before = len(observed)
        opened = call("agent_browser_open", session=session, url=alias)
        assert not opened.get("isError"), opened
        assert any(path == "/final" for path, _, _ in observed[before:])
        check_keywords()
        query = "/final?appeal=SupportingWikiPedia&id=org.wikipedia&keyword=%57IKIPEDIA&repeat=x%2By"
        result = call("agent_browser_eval", session=session,
                      script="({url:location.origin+" + json.dumps(query) + "})")
        masked_url = json_text(result)["url"]
        assert "wikipedia" not in masked_url.lower() and "~" in masked_url, result
        opened = call("agent_browser_open", session=session, url=masked_url)
        assert not opened.get("isError") and any(path == query for path, _, _ in observed), opened
        clicked = call("agent_browser_find", session=session, locator="text",
                       value="星云链接", exact=True, action="click")
        assert not clicked.get("isError"), clicked
        arrived = call("agent_browser_wait_for_text", session=session, text="fixture arrived")
        assert not arrived.get("isError"), arrived
        assert not call("agent_browser_close", session=session).get("isError")
        print("Existing and new environments share the configured entry; discovered ports stay isolated")
        mcp.stdin.close()
        mcp.wait(timeout=12)
