<!-- Draft of the pull request (base: claude/plan-step-2). Remove this file before it is opened. -->

You set a goal, and agents work on it until it is really reached, a limit ends the work, or they need you. This is step 3 of the approved plan: N10, N17 and N50 to N52, with the map, the shortening and the search of N53. How it works and what it can't do is in `docs/goals.md`, and what shows it in `spec/COVERAGE.md` (section Goals).

```
/goal bring this plan to completion and test it
/goal set Make the parser twice as fast
check: ./bench.sh
freeze: tests
/goal show 1
```

- **`plugins/goals`** keeps the goals and the graph of their work in the shared database. A planner makes work items, workers do them, and the harness looks for the proof: it runs your commands, and another agent judges the whole. No agent can close a goal, or change its proof or budget.
- **One budget** in rounds, tokens, time and money holds for all agents of a goal, also in several programs and after a restart.
- **`misan`** moves from `crates/tui` to `programs/misan`, since nothing in `crates/` may depend on a plugin. It and the assistant work on goals. A Discord chat can show, pause and stop them.
- **Text from private folders** doesn't reach a model elsewhere that wasn't cleared for them.

## Please look at these two

Both widen what runs without a question. The plan says "setting the goal with that exact text is the yes, until the goal ends, and going on with a goal after a restart renews it". That this covers the runs of the workers too is said nowhere in so many words.

1. **The agents of a goal run its check without a question**: the same tool, exactly the same words, the folder of the goal, in the foreground. A deny or ask rule, a later no, what always asks, and a shell script that an agent changed with a tool to do such a thing count more. The base has `Registry::agreed` for it.
2. **`goal go N` begins at once** and prints what runs. It still asks first if something goes to a service on another computer that you did not see in this program, if the goal is of another folder, or if a command has signs that nobody sees.

## Tests that expected something else before

- tests/agreed.rs: `the_same_command_asks_when_the_agent_calls_it` is now `the_agents_of_the_goal_run_its_check_without_a_question_and_nothing_else`; tests/cheats.rs: `the_yes_to_the_check_is_good_for_nothing_else` is now `the_yes_to_the_check_is_good_for_just_that_command_in_the_foreground`.
- tests/desk.rs: `after_a_restart_a_goal_waits_until_the_user_saw_its_checks_and_said_so` is now `after_a_restart_a_goal_waits_until_the_user_says_so_once_and_hears_what_runs`; programs/misan/tests/program.rs, `a_goal_is_set_on_the_command_line_and_worked_on_until_it_is_reached`: `goal no 1` goes on without anyone at the terminal.
- tests/ends.rs, `agents_that_ask_at_the_same_time_do_not_pass_the_budget_together`, and tests/engine.rs, `all_agents_draw_from_one_budget`: exactly the same numbers are wanted as before, unless a request was cut off at the end, which counts with what it may have taken. The stand-in counts those now.
- tests/ends.rs and tests/runs.rs ended the lines of all databases on the shared server, which made another test fail now and then. They end only their own.
- tests/proof.rs: `a_check_is_asked_about_each_time_and_a_no_is_no_pass` is now `a_check_that_the_user_agreed_to_does_not_ask_and_any_other_asks_each_time`.
- tests/whole.rs: `one_call_gives_a_session_all_that_belongs_to_a_goal`, `an_item_that_is_done_is_no_word_about_the_goal`, `what_changed_in_a_pause_opens_the_goals_again` (no question for the check any more); `what_only_the_user_can_change_ends_as_a_need_for_them` (its check is one that the user did not agree to).
- tests/ends.rs: `a_goal_approves_nothing_and_leaves_the_prompt_as_it_is`, `an_agent_can_say_what_it_needs_and_a_model_that_is_away_blocks`, `helpers_in_the_background_are_waited_for_and_end_with_the_goal`.
- tests/states.rs knows the new kind `criterion`. Only the setup changed in tests/common/proving.rs and in the sessions of tests/whole.rs: they have a model that judges.

## Tests

`cargo test --workspace --features claude --no-fail-fast` in a clone at 5f03ea0: 2,642 passed, 2 failed, 20 ignored (146fe1c, where the branch began: 2,179 passed, 1 failed, 19 ignored).
- The example in the README was taken for Rust. Repaired after that run, and not run again.
- `the_harness_adds_at_most_5_ms_to_a_request` failed in the whole run and in `scripts/base-alone.sh` (medians 5.1 to 6.4 ms), and passed 3 of 3 times by itself. **Open:** whether this branch made it slower. Nobody compared it with `claude/plan-step-2` on the same machine.

`scripts/base-alone.sh` stopped at that test, so it did not reach the rest.

Independent agents attacked each part, and each fault that they showed was repaired with a test that failed before.

**Skipped:** Windows, macOS and a real model, so also criterion 3.9.

## Limits

- The judgement is that of a model, and a weak one can be wrong both ways. What must be so should have a command.
- A shell script that a command wrote, and not a tool, isn't noticed behind a check. One that an agent wrote with a tool and that deletes files asks at each check.
- What the conversation in the same window changes while a goal is worked on is not among the calls of the goal.
- No command deletes a goal yet.
- A development database that was made on this branch before has to be made anew.

🤖 Generated with [Claude Code](https://claude.com/claude-code)

https://claude.ai/code/session_01JtGcUQgUEDsJxi5uX7WVRH
