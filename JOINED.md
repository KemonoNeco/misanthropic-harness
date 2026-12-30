# What is joined here

This branch, `claude/plan-joined`, holds all parts of the plan together. It is for checking, not for a pull request. This file goes before anything is merged into master.

## Commits that are in

| Branch | In |
|---|---|
| `plan-step-1-part-3` | 56c3ea0 |
| `plan-step-2` | 1391494 |
| `plan-step-2-programs` | b861f9c |
| `plan-issues` | aee313e, with 216 |
| `plan-step-3` | caf7726 |
| `plan-goal-money-and-search` | 23e496b |
| `plan-step-4` | c1a9dca |
| `plan-step-5`, with the terminal | 2793a54 |
| `plan-n61-bridge` | 235d056 |
| `plan-n62-traffic` | be7f75b |
| `plan-n64-security` | 8c9eb5d |

Not in: `plan-n63-approvals` (its session hasn't said that it is finished), 217 (has a fault), 218. `plan-n64-security-unrestricted` never comes in. Each branch keeps its own
`HANDOVER.md`; none is here.

## Changed while joining

Each merge says in its message how it was resolved. These repairs are not on the branches yet, as far as was looked:

| What | For | In |
|---|---|---|
| `Program::commands` gives a list that the program builds, not a part of a fixed one | all who add a command | af1c490 |
| A question for a password waited behind an open offer (`OneAtATime::secret`) | tools | b57bbfb |
| A worker who waits for a password gives up its place, and the clock stops (`Named`, `Asks`) | goals, tools | b97f406 |
| `Goals::beside` sets the workers of step 4 | step 4, bridge | 1533e3e |
| The bridge finds a database on the user's own server | bridge | 31df9be |
| `named.rs` opens no link to another computer, and `by_name` leaves out what is only guessed from `..` | bridge | 555ae74 |
| The clearance takes both ways to find names. What `echo` prints still asks, but for the home folder alone | issues, bridge | 555ae74 |
| No model can say yes to the start of a security test | security | 4fc5aa7 |

## Links

| Link | State | Test, or who has it |
|---|---|---|
| Each plugin is used by a program | **fails**: `containers`, `failover`, `security` | `each_plugin_is_of_use_in_a_program` in programs/misan/tests/together.rs. Step 4, security |
| Wrappers around `Approver` pass on everything | works | `whoever_stands_before_the_user_passes_on_all_that_is_asked`, same file |
| A worker uses the terminal, and the user types a password | works | `a_worker_of_a_goal_uses_the_terminal_and_the_user_types_the_password` in programs/misan/tests/links.rs |
| A worker uses self-made tools and added servers | built in, no test from here yet | tools, goals |
| One budget for a goal | works, but counts too much, see below | `all_agents_draw_from_one_budget` (goals), `a_model_that_takes_over_draws_from_the_budget_of_the_goal` (links.rs). None for the tool maker |
| Databases of any age end with the same tables | works | `a_database_of_any_age_ends_with_the_same_tables` and `no_step_changes_and_a_new_one_comes_last` in programs/misan/tests/tables.rs |
| One place for all containers | holds in the source | `no_program_builds_a_second_place_for_containers` in together.rs. No program uses containers yet |
| A recorded request is evidence of a goal | **missing**: traffic has its side (`Evidence`), goals don't use it | goals |
| Security testing runs as a goal | no test from here yet | security |
| Each decision is in the approval history | not joined yet | N63 |
| One way to search a goal | no test from here yet | bridge, money and search |
| Clearance and local models only hold everywhere | no test from here yet | each |
| A worker runs in a container | **missing**: not built into a program | step 4 |
| Requests from a worker's container are recorded | **missing**, traffic's README says so | step 4, traffic |
| All can be used in `misan` and `misan-assistant` | goals, tools, terminal, search, traffic and money: yes. Containers, failover, security: no | step 4, security |

## Known failures

- `it_finds_all_words_and_nodes_and_says_what_it_does_not_show` fails each time, on `plan-step-3` at caf7726 alone too. Goals.
- Each look at the proof of a goal counts a request that nobody makes (`Repeats` in plugins/goals/src/engine.rs), about 3,200 tokens in the test. Goals.
- `all_agents_draw_from_one_budget` and `agents_that_ask_at_the_same_time_do_not_pass_the_budget_together` count too much now and then under load. Goals.
- `the_user_hears_of_it_also_if_the_turn_is_stopped_just_then` in plugins/budget failed once in a whole run, not in 8 runs alone. Money.

Nothing here ran on Windows, macOS or with a real model.
