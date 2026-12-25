#!/bin/bash
# The general models that battery.sh had not run when it was stopped: the 9B without thinking, and Gemma.
cd "$(dirname "$0")"
eval "$(sed -n '/^SERVER=/,/^model() {/p' battery.sh | head -n -1)"
eval "$(sed -n '/^model() {/,/^}/p' battery.sh)"
model Qwen3.5-9B-Q4_K_M.gguf 16384 "qwen3.5-9b-nothink harness-nothink 3"
model gemma-4-E4B-it-Q4_K_M.gguf 16384 "gemma4-e4b-nothink harness-nothink 3" "gemma4-e4b-think harness 3"
echo rest done
