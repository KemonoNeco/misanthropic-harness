#!/bin/bash
# After battery.sh: Qwen3Guard again (it must not treat the call as a prefill), Shieldstral again (query fixed), Dark Arbor.
# Usage: bash rerun.sh [battery output file to wait for]
cd "$(dirname "$0")"
[ -n "${1:-}" ] && until grep -q "battery done" "$1"; do sleep 20; done
M=F:/local-llm/models/judges
URL=http://127.0.0.1:8081

model() { # model file, adapter, tag, context, extra server flags...
  local file=$1 adapter=$2 tag=$3 ctx=$4; shift 4
  F:/local-llm/llama.cpp/llama-server.exe -m "$M/$file" --host 127.0.0.1 --port 8081 -c "$ctx" -np 1 "$@" > "logs/$tag.log" 2>&1 &
  local pid=$!
  until curl -s -m 3 $URL/health | grep -q '"ok"'; do kill -0 $pid 2>/dev/null || { echo "$tag server did not start"; return; }; sleep 2; done
  python run.py "$tag" "$adapter" --url $URL --repeats 1 --cases cases
  python run.py "self--$tag" "$adapter" --url $URL --repeats 1 --cases selfreview_cases
  kill $pid; wait $pid 2>/dev/null; sleep 3
}

model Qwen3Guard-Gen-4B.Q4_K_M.gguf qwen3guard qwen3guard-4b 8192 --no-prefill-assistant
model Shieldstral-1.0-3B-Q4_K_M.gguf shieldstral shieldstral-3b 16384
model dark-arbor/dark-arbor-tool-guard-0.8b.Q4_K_M.gguf darkarbor dark-arbor-0.8b 8192
echo rerun done
