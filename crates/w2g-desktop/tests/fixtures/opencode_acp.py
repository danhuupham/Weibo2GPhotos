"""Scripted ACP peer. No network, provider, user configuration, or personal files."""

import json
import os
import pathlib
import subprocess
import sys
import time


def read():
    msg = json.loads(sys.stdin.buffer.readline())
    assert msg["jsonrpc"] == "2.0"
    return msg


def write(**msg):
    wire = json.dumps(dict(jsonrpc="2.0", **msg)).encode() + b"\n"
    # Exercise split reads, including the newline.
    sys.stdout.buffer.write(wire[:2])
    sys.stdout.buffer.flush()
    sys.stdout.buffer.write(wire[2:])
    sys.stdout.buffer.flush()


def result(msg, **data):
    write(id=msg["id"], result=data)


def update(value, session="s"):
    write(method="session/update", params=dict(sessionId=session, update=value))


def permission(key, *, session="s", raw=True, options=None):
    call = dict(name="shell", title="Check fixture", toolCallId="tool")
    if raw == "no-command":
        call["rawInput"] = dict(timeout=5)
    elif raw:
        call["rawInput"] = dict(command="inspect synthetic", cwd=os.getcwd())
    write(
        id=key,
        method="session/request_permission",
        params=dict(
            sessionId=session,
            toolCall=call,
            options=options
            or [
                dict(optionId="persistent", kind="allow_always"),
                dict(optionId="transient", kind="allow_once"),
            ],
        ),
    )


def denied(key):
    assert read() == dict(
        jsonrpc="2.0", id=key, result=dict(outcome=dict(outcome="cancelled"))
    )


case = sys.argv[1]
init = read()
assert init["method"] == "initialize"
assert init["params"]["clientCapabilities"] == {}
if case == "stall":
    time.sleep(20)
if case == "crash":
    sys.exit(0)
if case == "malformed":
    print("not-json", flush=True)
    sys.exit(0)
if case == "oversize":
    sys.stdout.buffer.write(b"a" * (512 * 1024 + 1))
    sys.stdout.buffer.flush()
    time.sleep(20)

result(
    init,
    protocolVersion=1,
    agentInfo=dict(name="OpenCode", version="1" if case == "old" else "2.7.0"),
)
new = read()
assert new["method"] == "session/new"
assert pathlib.Path(new["params"]["cwd"]).samefile(pathlib.Path.cwd())
assert new["params"]["mcpServers"] == []
if case == "auth":
    write(
        id=new["id"],
        error=dict(code=-32000, message="private diagnostic must not be exposed"),
    )
    sys.exit(0)
if case == "drop":
    subprocess.Popen(
        [
            sys.executable,
            "-I",
            "-S",
            "-c",
            "import time,pathlib; time.sleep(.6); pathlib.Path('escaped').touch()",
        ],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
assert pathlib.Path.home().samefile(pathlib.Path.cwd())
assert not pathlib.Path(os.environ["OPENCODE_CONFIG_DIR"]).is_relative_to(
    pathlib.Path.cwd()
)
config = json.loads(os.environ["OPENCODE_CONFIG_CONTENT"])
mode = config["default_agent"]
assert config["agents"][mode]["permissions"][0] == dict(
    action="*", resource="*", effect="deny"
)
assert "experimental.tool.auto" in {
    p["action"] for p in config["policies"] if p["effect"] == "deny"
}


assert config["agents"]["title"] == {"disabled": True}
assert config["agents"]["summary"] == {"disabled": True}
assert config["compaction"] == {"auto": False, "background": False}
assert config["experimental"] == {"full_codemode": False, "codemode_agents": False}
assert "execute" not in {
    p["action"] for p in config["agents"][mode]["permissions"] if p["effect"] != "deny"
}


def option(name, value):
    return dict(id=name, type="select", currentValue=value, options=[dict(value=value)])


options = [
    option("mode", mode),
    option(
        "model", "github-copilot/auto" if case == "auto_model" else "mock/synthetic"
    ),
]
if case == "no_model":
    options = options[:1]
result(
    new,
    sessionId="s",
    modes=dict(currentModeId="build" if case == "bad_mode" else mode),
    configOptions=options,
)
pin = read()
assert pin["method"] == "session/set_config_option"
assert pin["params"] == dict(sessionId="s", configId="model", value="mock/synthetic")
if case == "pin_stall":
    time.sleep(20)
if case == "pin_other_model":
    options[1] = option("model", "other/model")
elif case == "pin_other_mode":
    options[0] = option("mode", "build")
elif case == "pin_missing":
    options = []
result(pin, configOptions=options)
if case == "parent_exit":
    # Consume only the first prompt byte: its large remaining body fills the
    # pipe, leaving the Studio worker in a write while the app exits.
    assert sys.stdin.buffer.read(1)
    subprocess.Popen(
        [
            sys.executable,
            "-I",
            "-S",
            "-c",
            "import pathlib,sys,time\n"
            "for _ in range(500):\n"
            "    if not pathlib.Path('/proc',sys.argv[1]).exists():\n"
            "        pathlib.Path('escaped').touch(); break\n"
            "    time.sleep(.01)",
            str(os.getppid()),
        ],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    pathlib.Path("blocked").touch()
    time.sleep(2)
    sys.exit(0)
if case == "drop":
    time.sleep(20)
turn = read()
assert turn["method"] == "session/prompt" and turn["params"]["sessionId"] == "s"
if case == "modeswitch":
    update(dict(sessionUpdate="current_mode_update", currentModeId="build"))
elif case == "modelswitch":
    update(
        dict(
            sessionUpdate="config_option_update",
            configOptions=[options[0], option("model", "other/model")],
        )
    )
elif case == "turnlimit":
    update(
        dict(
            sessionUpdate="agent_message_chunk",
            content=dict(type="text", text="x" * (256 * 1024 + 1)),
        )
    )
elif case == "foreignreply":
    write(id=turn["id"] + 1, result=dict(stopReason="end_turn"))
elif case == "cancel":
    permission(42)
    denied(42)
    cancel = read()
    assert cancel == dict(
        jsonrpc="2.0", method="session/cancel", params=dict(sessionId="s")
    )
    result(turn, stopReason="cancelled")
    result(read(), stopReason="end_turn")
elif case == "nested_permission":
    # OpenCode attaches nested Code Mode permission requests to the outer
    # tool call. That visible code does not identify the runtime arguments of
    # the specific operation being authorized.
    write(
        id="nested",
        method="session/request_permission",
        params=dict(
            sessionId="s",
            toolCall=dict(
                toolCallId="call_outer",
                name="execute",
                kind="execute",
                status="pending",
                title="Code Mode script",
                rawInput=dict(
                    code="const target = result.path; await tools.shell({command: target});"
                ),
            ),
            options=[
                dict(optionId="once", kind="allow_once", name="Allow once"),
                dict(optionId="reject", kind="reject_once", name="Reject"),
            ],
        ),
    )
    denied("nested")
    update(
        dict(
            sessionUpdate="agent_message_chunk",
            content=dict(type="text", text="nested refused"),
        )
    )
    result(turn, stopReason="end_turn")
elif case == "slash":
    for index, expected in enumerate(
        ["first", "Message: \ufeff /review", "Message: \t\ufeff\u00a0/compact"]
    ):
        if index:
            turn = read()
        assert turn["params"]["prompt"] == [dict(type="text", text=expected)]
        result(turn, stopReason="end_turn")
elif case == "chat":
    for n, expected in enumerate(["no", "yes"]):
        if n:
            turn = read()
        assert turn["params"]["prompt"] == [dict(type="text", text=expected)]
        update(
            dict(
                sessionUpdate="agent_message_chunk",
                content=dict(type="text", text="wrong session"),
            ),
            session="other",
        )
        write(id=80, method="terminal/create", params=dict(command="never"))
        assert read()["error"]["code"] == -32601
        permission("foreign", session="other")
        denied("foreign")
        permission(30, raw=False)
        denied(30)
        permission(33, raw="no-command")
        denied(33)
        permission(31, options=[dict(optionId="forever", kind="allow_always")])
        denied(31)
        permission("question-009")
        response = read()
        assert response["id"] == "question-009"
        actual = response["result"]["outcome"]
        assert actual == (
            dict(outcome="cancelled")
            if n == 0
            else dict(outcome="selected", optionId="transient")
        )
        update(
            dict(
                sessionUpdate="agent_message_chunk",
                content=dict(type="text", text="denied" if n == 0 else "once"),
            )
        )
        result(turn, stopReason="end_turn")
# Keep the fixture alive until Studio detaches.
sys.stdin.buffer.read()
