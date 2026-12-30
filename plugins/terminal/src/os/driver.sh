# What bash does whenever it would show a prompt, so also after Ctrl-C. Commands come by a pipe of their own and not by the terminal, so
# each one comes whole, and nothing that a program left unread is taken for a command.
# The brackets keep all of this out of what `set -x` shows.
{ __misan_status=$?; } 2>/dev/null
if [[ -v MISAN_TERMINAL_WAY ]]; then
  export -n PROMPT_COMMAND
  exec 9<"$MISAN_TERMINAL_WAY/in" 8>"$MISAN_TERMINAL_WAY/out" || exit
  unset MISAN_TERMINAL_WAY
  # The guard knows neither aliases of an earlier line nor the history.
  shopt -u expand_aliases
  set +H
  PS1= PS2=
fi 2>/dev/null
# With `builtin`, since a command can make a function with one of these names.
while :; do
  {
    builtin printf 'idle %s %s\0' "$__misan_status" "$PWD" >&8
    # Else `cd -` and `popd` lead to where only this shell knows.
    builtin unset OLDPWD
    builtin dirs -c
    # An earlier command can have made it a variable that changes what is put into it.
    builtin unset -n __misan_command
    builtin unset -v __misan_command || exit
    # With a time limit of its own, since else it takes that of TMOUT.
    IFS= builtin read -r -d '' -t 1000000000 -u 9 __misan_command || exit
  } 2>/dev/null
  # So that `$?` is what the command before left.
  if [[ $__misan_status == 0 ]]; then
    builtin eval "$__misan_command" 8>&- 9<&-
  else
    (builtin exit "$__misan_status") || builtin eval "$__misan_command" 8>&- 9<&-
  fi
  { __misan_status=$?; } 2>/dev/null
done
# Only a `break` gets here. Now bash reads the terminal, and does this again once it gets a line.
{ builtin printf 'again\0' >&8; } 2>/dev/null
