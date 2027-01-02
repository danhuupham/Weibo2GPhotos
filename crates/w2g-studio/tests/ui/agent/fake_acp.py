"""Synthetic OpenCode stdio peer for the isolated Studio UI test; no tools run."""
import json
import os
import sys
from pathlib import Path


def emit(**message):
    print(json.dumps({"jsonrpc": "2.0", **message}), flush=True)


def chunk(text):
    emit(method="session/update", params={"sessionId": "test", "update": {
        "sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}
    }})


def choice(name, value):
    return {"id": name, "type": "select", "currentValue": value, "options": [{"value": value}]}


def main():
    if sys.argv[1:] != ["acp"]:
        return 1
    mode = json.loads(os.environ["OPENCODE_CONFIG_CONTENT"])["default_agent"]
    turn = None
    for line in sys.stdin:
        msg = json.loads(line)
        method = msg.get("method")
        if method == "initialize":
            emit(id=msg["id"], result={"protocolVersion": 1, "agentInfo": {
                "name": "OpenCode", "version": "2.7.0"
            }})
        elif method == "session/new":
            assert Path(msg["params"]["cwd"]) == Path.cwd()
            assert Path("AGENTS.md").is_file()
            Path("synthetic-agent-pid").write_text(str(os.getpid()), encoding="ascii")
            emit(id=msg["id"], result={"sessionId": "test", "modes": {"currentModeId": mode},
                "configOptions": [choice("model", "fixture/offline"), choice("mode", mode)]})
        elif method == "session/set_config_option":
            assert msg["params"] == {"sessionId": "test", "configId": "model", "value": "fixture/offline"}
            emit(id=msg["id"], result={"configOptions": [choice("model", "fixture/offline"), choice("mode", mode)]})
        elif method == "session/prompt":
            Path("synthetic-prompt-received").touch()
            turn = msg["id"]
            text = msg["params"]["prompt"][0]["text"]
            if "First synthetic request" in text:
                assert "skills guide --brief" in text
                assert text.count("Đặt tên album: Sen xanh.") == 1
                chunk("Synthetic streamed response")
                emit(id="ask", method="session/request_permission", params={
                    "sessionId": "test", "options": [{"kind": "allow_once", "optionId": "once"}],
                    "toolCall": {"toolCallId": "fixture-call", "name": "shell", "title": "Synthetic request",
                        "rawInput": {"command": "no-op", "cwd": str(Path.cwd())}}
                })
            elif text == "Second synthetic request":
                chunk("Synthetic still running")
            else:
                return 2
        elif msg.get("id") == "ask":
            assert msg["result"]["outcome"] == {"outcome": "cancelled"}
            chunk("Synthetic denial received")
            emit(id=turn, result={"stopReason": "end_turn"})
        elif method == "session/cancel":
            emit(id=turn, result={"stopReason": "cancelled"})
        else:
            return 3
    return 0


if __name__ == "__main__":
    sys.exit(main())
