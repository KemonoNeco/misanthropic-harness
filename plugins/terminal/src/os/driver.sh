# What bash does whenever it would show a prompt, so also after Ctrl-C. Commands come by a pipe of their own and not by the terminal, so
# each one comes whole, and nothing that a program left unread is taken for a command.
__misan_status=$?
if [[ -v MISAN_TERMINAL_WAY ]]; then
  export -n PROMPT_COMMAND
  exec 9<"$MISAN_TERMINAL_WAY/in" 8>"$MISAN_TERMINAL_WAY/out" || exit
  unset MISAN_TERMINAL_WAY
  # The guard knows neither aliases of an earlier line nor the history.
  shopt -u expand_aliases
  set +H
  PS1= PS2=
fi
while :; do
  printf 'idle %s %s\0' "$__misan_status" "$PWD" >&8
  # Else `cd -` and `popd` lead to where only this shell knows.
  unset OLDPWD
  dirs -c
  IFS= read -r -d '' -u 9 __misan_command || exit
  eval "$__misan_command" 8>&- 9<&-
  __misan_status=$?
done
