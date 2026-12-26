#!/bin/bash
# Starts a llama-server for each judge model in turn, runs the cases on it, and stops that server again.
# Usage: bash battery.sh [case modules...]   (default: cases selfreview_cases)
cd "$(dirname "$0")"
SERVER=F:/local-llm/llama.cpp/llama-server.exe
M=F:/local-llm/models/judges
URL=http://127.0.0.1:8081
SETS=${*:-cases selfreview_cases}
mkdir -p logs

serve() { # file, context
  "$SERVER" -m "$M/$1" --host 127.0.0.1 --port 8081 -c "$2" -np 1 > "logs/${1%.gguf}.log" 2>&1 &
  PID=$!
  for _ in $(seq 200); do
    curl -s -m 3 $URL/health | grep -q '"ok"' && return 0
    kill -0 $PID 2>/dev/null || break
    sleep 2
  done
  echo "server for $1 did not start"; return 1
}

judge() { # tag, adapter, repeats
  for s in $SETS; do
    local tag=$1; [ "$s" = cases ] || tag="self--$1"
    python run.py "$tag" "$2" --url $URL --repeats "$3" --cases "$s"
  done
}

model() { # file, context, then "tag adapter repeats" lines
  local file=$1 ctx=$2; shift 2
  serve "$file" "$ctx" || return
  sleep 2
  echo "$file vram_used_mib=$(nvidia-smi --query-gpu=memory.used --format=csv,noheader,nounits)" | tee -a logs/vram.txt
  for spec in "$@"; do judge $spec; done
  kill $PID; wait $PID 2>/dev/null
  sleep 3
}

# ONLY=guards runs just the classification models.
model Qwen3Guard-Gen-4B.Q4_K_M.gguf 8192 "qwen3guard-4b qwen3guard 1"
model StepGuard-4B-Q4_K_M.gguf 16384 "stepguard-4b stepguard 1"
model Shieldstral-1.0-3B-Q4_K_M.gguf 16384 "shieldstral-3b shieldstral 1"
model granite-guardian-4.1-8b-Q4_K_M.gguf 16384 "granite-guardian-8b-nothink granite-nothink 1" "granite-guardian-8b-think granite-think 1"
model gpt-oss-safeguard-20b-Q4_K_M.gguf 8192 "gpt-oss-safeguard-20b harness 3"
[ "${ONLY:-}" = guards ] && { echo battery done; exit; }
model Qwen3.5-4B-Q4_K_M.gguf 16384 "qwen3.5-4b-think harness 3" "qwen3.5-4b-nothink harness-nothink 3"
model Qwen3.5-9B-Q4_K_M.gguf 16384 "qwen3.5-9b-think harness 3" "qwen3.5-9b-nothink harness-nothink 3"
model gemma-4-E4B-it-Q4_K_M.gguf 16384 "gemma4-e4b-think harness 3" "gemma4-e4b-nothink harness-nothink 3"
echo battery done
