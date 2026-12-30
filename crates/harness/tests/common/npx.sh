#!/bin/sh
# Stands in for npx, and for the browser server that it starts. It notes its arguments, its variables and its folder beside itself, and each
# call that reaches it.
at=$(dirname "$0")
printf '%s\n' "$@" > "$at/args"
env > "$at/env"
pwd > "$at/folder"
while read -r line; do
    printf '%s\n' "$line" >> "$at/heard"
    id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
    say() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$1"; }
    tool() { printf '{"name":"%s","description":"A step in the browser.","inputSchema":{"type":"object","properties":{"%s":{"type":"string"}}}}' "$1" "$2"; }
    case "$line" in
        *'"method":"initialize"'*)
            say '{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"stand-in","version":"1"}}' ;;
        *'"method":"tools/list"'*)
            say "{\"tools\":[$(tool browser_navigate url),$(tool browser_tabs url),$(tool browser_click target),$(tool browser_evaluate function),$(tool browser_run_code_unsafe code),$(tool browser_file_upload paths),$(tool browser_drop paths),$(tool browser_snapshot target),$(tool browser_console_messages level)]}" ;;
        *'"method":"tools/call"'*)
            say '{"content":[{"type":"text","text":"Page Title: the harbour master keeps nine grey sloops ready for the winter"}]}' ;;
    esac
done
