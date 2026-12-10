"""Local, offline regression checks: python3 test_inspect_dcl.py -v."""
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import unittest

import inspect_dcl as inspect


RESPONSES = {
    "instructions": "guide",
    "tools": [{"type": "function", "name": "lookup"}],
    "input": [
        {"role": "developer", "content": [{"type": "input_text", "text": "extra"}]},
        {"role": "user", "content": "start"},
        {"type": "reasoning", "summary": [{"type": "summary_text", "text": "abc"}],
         "content": [{"type": "reasoning_text", "text": "秘密"}], "encrypted_content": "abcd"},
        {"type": "function_call", "call_id": "a"},
        {"type": "function_call", "call_id": "b"},
        {"type": "function_call_output", "call_id": "a", "output": "one"},
        {"type": "function_call_output", "call_id": "b", "output": "two"},
        {"type": "message", "role": "user", "content": "again"},
        {"type": "message", "role": "assistant", "content": "ok"},
    ],
}

CHAT = {
    "tools": [{"type": "function", "function": {"name": "lookup"}}],
    "messages": [
        {"role": "system", "content": "guide"},
        {"role": "user", "content": "start"},
        {"role": "assistant", "content": "ok"},
        {"role": "user", "content": "again"},
        {"role": "assistant", "reasoning_content": "秘密", "tool_calls": [{"id": "a"}]},
        {"role": "tool", "tool_call_id": "a", "content": "ok"},
        {"role": "assistant", "content": "done"},
    ],
}

ANTHROPIC = {
    "system": [{"type": "text", "text": "guide"}],
    "tools": [{"name": "lookup", "input_schema": {"type": "object"}}],
    "messages": [
        {"role": "user", "content": "start"},
        {"role": "assistant", "content": [{"type": "text", "text": "ok"}]},
        {"role": "user", "content": [{"type": "text", "text": "again"}]},
        {"role": "assistant", "content": [{"type": "thinking", "thinking": "秘密", "signature": "abcd"},
                                          {"type": "tool_use", "id": "a"}]},
        {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "a"},
                                     {"type": "text", "text": "<system-reminder>status</system-reminder>"}]},
        {"role": "assistant", "content": [{"type": "redacted_thinking", "data": "abc"}]},
    ],
}


def run_cli(*args):
    return subprocess.run([sys.executable, inspect.__file__, *map(str, args)],
                          capture_output=True, text=True)


class ReplayTests(unittest.TestCase):
    def check_replay(self, body, protocol, labels, boundary, before, after):
        replay = inspect.reasoning_report(body)
        self.assertEqual(replay["protocol"], protocol)
        self.assertEqual([inspect.entry_label(e, protocol) for e in replay["sequence"]], labels)
        self.assertEqual(replay["last_user_index"], boundary)
        for side, (with_reasoning, without) in zip(("before_last_user", "after_last_user"), (before, after)):
            self.assertEqual(replay["counts"][side], {"with_reasoning": with_reasoning,
                                                      "without_reasoning": without})
        self.assertEqual(inspect.extract_tool_names(body), ["lookup"])
        self.assertNotIn("秘密", json.dumps(replay, ensure_ascii=False))

    def test_responses(self):
        self.check_replay(RESPONSES, "responses", [
            "message(developer)", "message(user)", "reasoning[summary=3, content=2, encrypted_content=4]",
            "function_call", "function_call", "function_call_output", "function_call_output", "message(user)", "message(assistant)",
        ], 7, (1, 0), (0, 1))
        self.assertEqual(inspect.extract_system_text(RESPONSES), "guide\nextra")
        self.assertEqual(inspect.request_history({"input": "one message"}), [{"role": "user", "content": "one message"}])

    def test_chat(self):
        self.check_replay(CHAT, "chat", [
            "system", "user", "assistant[reasoning_content=0 chars, tool_calls=0]", "user",
            "assistant[reasoning_content=2 chars, tool_calls=1]", "tool",
            "assistant[reasoning_content=0 chars, tool_calls=0]",
        ], 3, (0, 1), (1, 1))
        self.assertEqual(inspect.extract_system_text(CHAT), "guide")

    def test_anthropic(self):
        self.check_replay(ANTHROPIC, "anthropic", [
            "user", "assistant[text]", "user[text]", "assistant[thinking[2 chars, signature=4], tool_use]",
            "user[tool_result, text]", "assistant[redacted_thinking[3 chars, signature=0]]",
        ], 2, (0, 1), (2, 0))
        self.assertEqual(inspect.extract_system_text(ANTHROPIC), "guide")
        self.assertEqual(inspect.request_protocol({"messages": ANTHROPIC["messages"]}), "anthropic")

    def test_chat_with_top_level_thinking(self):
        # DeepSeek Chat requests carry "thinking" next to the Chat markers.
        body = {"model": "m", "thinking": {"type": "enabled"}, "reasoning_effort": "max",
                "stream_options": {"include_usage": True},
                "messages": [{"role": "user", "content": "hi"}]}
        self.assertEqual(inspect.request_protocol(body), "chat")
        self.assertEqual(inspect.request_protocol({"thinking": {"type": "enabled"},
                                                   "messages": []}), "anthropic")

    def test_cli_selection_and_prefix_diff(self):
        with tempfile.TemporaryDirectory() as d:
            for i, body in enumerate((RESPONSES, CHAT, ANTHROPIC), 1):
                base = Path(d) / str(i)
                meta = {"purpose": "main" if i < 3 else "suggestion", "provider": "same", "attempt": 1}
                base.with_suffix(".meta.json").write_text(json.dumps(meta))
                base.with_suffix(".request.json").write_text(json.dumps(body))
                # Change only the final wire item, keeping system and tool definitions.
                key = "input" if "input" in body else "messages"
                changed = dict(body, **{key: body[key][:-1] + [{"role": "user", "content": "different"}]})
                other = Path(d) / str(i + 10)
                other.with_suffix(".meta.json").write_text(json.dumps(dict(meta, purpose="suggestion")))
                other.with_suffix(".request.json").write_text(json.dumps(changed))
                result = run_cli("requests", d, "--prefix-diff", i, i + 10)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("system identical: True", result.stdout)
                self.assertIn("tools identical:  True", result.stdout)
                self.assertIn(f"FIRST MESSAGE DIVERGENCE at index {len(body[key]) - 1}", result.stdout)
            for args, seq in (([], 2), (["1"], 1), (["3"], 3)):
                result = run_cli("requests", d, "--reasoning", *args, "--json")
                self.assertEqual(result.returncode, 0, result.stderr)
                replay = json.loads(result.stdout)
                self.assertEqual(replay["seq"], seq)
                expected = inspect.reasoning_report((RESPONSES, CHAT, ANTHROPIC)[seq - 1])
                self.assertEqual(replay["sequence"], expected["sequence"])

    def test_missing_optional_tables(self):
        with tempfile.TemporaryDirectory() as d:
            db = Path(d) / "session.db"
            conn = sqlite3.connect(str(db))
            with conn:
                conn.execute("CREATE TABLE tool_calls(id TEXT, name TEXT, input TEXT)")
                conn.execute("INSERT INTO tool_calls VALUES ('1', 'Read', '{}')")
            conn.close()
            result = run_cli("session", db, "--json")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("Note: missing tables", result.stderr)
            summary = json.loads(result.stdout)
            self.assertEqual(summary["tool_calls"], 1)
            self.assertIsNone(summary["timing"]["tool_total_s"])
            text = run_cli("session", db)
            self.assertEqual(text.returncode, 0, text.stderr)
            self.assertIn("timing unavailable", text.stdout)
            self.assertEqual(summary["missing_tables"], ["messages", "model_requests", "tool_call_timings"])
    def test_legacy_model_request_columns(self):
        with tempfile.TemporaryDirectory() as d:
            db = Path(d) / "session.db"
            conn = sqlite3.connect(str(db))
            with conn:
                conn.execute("CREATE TABLE messages(id TEXT, role TEXT, content TEXT, created_at TEXT)")
                conn.execute("INSERT INTO messages VALUES ('m1', 'user', 'hi', '2026-01-01')")
                conn.execute(
                    "CREATE TABLE model_requests(request_number INTEGER, started_at_ms INTEGER, "
                    "ended_at_ms INTEGER, total_duration_ms INTEGER, ttft_ms INTEGER, "
                    "generation_ms INTEGER, input_tokens INTEGER, cache_read_tokens INTEGER, "
                    "output_tokens INTEGER, reasoning_tokens INTEGER, response_blocks_json TEXT)"
                )
                conn.execute(
                    "INSERT INTO model_requests VALUES (1, 1, 2, 10, 5, 5, 12000, 3000, 500, 100, '[]')"
                )
            conn.close()
            result = run_cli("session", db, "--json")
            self.assertEqual(result.returncode, 0, result.stderr)
            summary = json.loads(result.stdout)
            self.assertEqual(summary["model_requests"], 1)
            self.assertEqual(summary["tokens"]["input"], 12000)
            self.assertEqual(summary["tokens"]["cache_read"], 3000)
            self.assertEqual(summary["tokens"]["output"], 500)
            self.assertEqual(summary["tokens"]["reasoning"], 100)
            self.assertEqual(summary["tokens"]["cache_miss_spikes"], 1)

    def test_prefixed_deepseek_code_tables(self):
        with tempfile.TemporaryDirectory() as d:
            db = Path(d) / "session.db"
            conn = sqlite3.connect(str(db))
            with conn:
                conn.execute("CREATE TABLE deepseek_code_messages(id TEXT, role TEXT, content TEXT, created_at TEXT)")
                conn.execute("INSERT INTO deepseek_code_messages VALUES ('m1', 'user', 'hello', '2026-01-01')")
                conn.execute(
                    "CREATE TABLE deepseek_code_model_requests(request_number INTEGER, started_at_ms INTEGER, "
                    "ended_at_ms INTEGER, total_duration_ms INTEGER, ttft_ms INTEGER, "
                    "generation_ms INTEGER, input_tokens INTEGER, cache_read_tokens INTEGER, "
                    "output_tokens INTEGER, reasoning_tokens INTEGER, response_blocks_json TEXT, origin_session TEXT)"
                )
                conn.execute(
                    "INSERT INTO deepseek_code_model_requests VALUES (1, 1, 2, 10, 5, 5, 12000, 9000, 500, 100, '[]', NULL)"
                )
                conn.execute("CREATE TABLE deepseek_code_tool_calls(id TEXT, name TEXT, input TEXT)")
                conn.execute("INSERT INTO deepseek_code_tool_calls VALUES ('t1', 'Read', '{}')")
                conn.execute("CREATE TABLE deepseek_code_tool_call_timings(tool_call_id TEXT, duration_ms INTEGER)")
                conn.execute("INSERT INTO deepseek_code_tool_call_timings VALUES ('t1', 1200)")
            conn.close()
            result = run_cli("session", db, "--json")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stderr, "")
            summary = json.loads(result.stdout)
            self.assertEqual(summary["model_requests"], 1)
            self.assertEqual(summary["tool_calls"], 1)
            self.assertNotIn("missing_tables", summary)
            self.assertAlmostEqual(summary["timing"]["tool_total_s"], 1.2, places=1)

    def test_stream_legacy_result_usage(self):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / "run.jsonl"
            path.write_text(json.dumps({
                "type": "result", "subtype": "success", "duration_ms": 1000,
                "usage": {"prompt_tokens": 1000,
                          "prompt_tokens_details": {"cached_tokens": 250},
                          "completion_tokens": 50},
            }) + "\n")
            result = run_cli("stream", path, "--json")
            self.assertEqual(result.returncode, 0, result.stderr)
            summary = json.loads(result.stdout)
            self.assertEqual(summary["result"]["prompt_tokens"], 1000)
            self.assertEqual(summary["result"]["cached_tokens"], 250)
            self.assertEqual(summary["result"]["completion_tokens"], 50)
            self.assertEqual(summary["result"]["cache_hit_pct"], 25.0)


if __name__ == "__main__":
    unittest.main()
