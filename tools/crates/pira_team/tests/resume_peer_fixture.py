"""Record fake-peer ingress and flushed replies, not launcher enqueue intentions."""
import json


class ResumePeer:
    def __init__(self, fixture):
        peer = fixture.root / "codex"
        self.path = peer.with_suffix(".wire")
        source = peer.read_text()
        send = "def send(value):\n    print(json.dumps(value), flush=True)"
        received = '    method, params = request["method"], request.get("params", {})'
        assert source.count(send) == source.count(received) == 1
        source = source.replace(send, '''def record(kind, method, id, thread=None, setting=None):
    row = [Path.cwd().name, kind, method, id, thread, setting]
    if (kind, method) == ("request", "thread/resume"):
        manifest = json.loads((home.parent / "manifest.json").read_text())
        row.append([manifest["revision"], manifest.get("resume_delivery_uncertain")])
    with Path(__file__).with_suffix(".wire").open("a") as log:
        print(json.dumps(row), file=log)

def send(value):
    print(json.dumps(value), flush=True)
    if "method" in value:
        p = value.get("params", {})
        record("event", value["method"], None, p.get("threadId"), p.get("turn", {}).get("id"))
    else:
        r = value.get("result", {})
        record("reply", method, value.get("id"), r.get("thread", {}).get("id"),
               [r.get("approvalPolicy"), r.get("sandbox")])
''')
        peer.write_text(source.replace(received, received + '''
    record("request", method, request.get("id"), params.get("threadId"), params.get("model"))
    if method == "thread/resume" and os.environ.get("TEAM_DROP_RESUME_IN") == Path.cwd().name:
        sys.exit(7)
'''))

    def rows(self):
        return [json.loads(line) for line in self.path.read_text().splitlines()]

    def execution(self):
        return [row for row in self.rows() if row[2] in ("thread/start", "thread/resume", "turn/start")]
