#!/bin/sh
# A stand-in for `mnemosyne mcp`: speaks MCP (JSON-RPC, one message per line)
# over stdio with canned answers, and appends every request it receives to
# $MNEMOSYNE_FAKE_LOG. Used by the tests; never by Oscar itself.
log="${MNEMOSYNE_FAKE_LOG:-/dev/null}"
recall="${MNEMOSYNE_FAKE_RECALL:-default}"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$log"
  id=$(printf '%s' "$line" | sed -n 's/^{[^{]*"id":\([0-9][0-9]*\).*/\1/p')
  [ -z "$id" ] && continue
  case "$line" in
    *'"method":"initialize"'*)
      result='{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"fake-mnemosyne","version":"0"}}' ;;
    *'"method":"tools/list"'*)
      result='{"tools":[{"name":"mnemosyne_recall","inputSchema":{"type":"object"}},{"name":"mnemosyne_remember","inputSchema":{"type":"object"}}]}' ;;
    *'"name":"mnemosyne_recall"'*)
      if [ "$recall" = "error" ]; then
        result='{"content":[{"type":"text","text":"database is locked"}],"isError":true}'
      else
        result='{"content":[{"type":"text","text":"{\"status\":\"ok\",\"count\":3,\"results\":[{\"id\":\"m1\",\"content\":\"The production deploy server is web-1 in Frankfurt\",\"source\":\"fact\",\"score\":0.8,\"fts_score\":0.6,\"importance\":0.7,\"timestamp\":\"2026-10-01T10:00:00\"},{\"id\":\"m2\",\"content\":\"[ASSISTANT] I deployed to the server web-1 yesterday\",\"source\":\"conversation\",\"score\":0.9,\"fts_score\":0.9,\"importance\":0.15},{\"id\":\"m3\",\"content\":\"The user likes green tea in the morning\",\"source\":\"preference\",\"score\":0.7,\"fts_score\":0.1,\"importance\":0.9}]}"}]}'
      fi ;;
    *'"name":"mnemosyne_recall_canonical"'*)
      result='{"content":[{"type":"text","text":"{\"mode\":\"search\",\"results\":[]}"}]}' ;;
    *'"name":"mnemosyne_remember"'*)
      result='{"content":[{"type":"text","text":"{\"status\":\"stored\",\"memory_id\":\"m9\",\"bank\":\"default\"}"}]}' ;;
    *'"name":"mnemosyne_stats"'*)
      result='{"content":[{"type":"text","text":"{\"provider\":\"mnemosyne\",\"stats\":{\"total_memories\":42}}"}]}' ;;
    *)
      result='{"content":[{"type":"text","text":"{\"status\":\"ok\"}"}]}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
