# What is joined here

This branch, `claude/plan-joined`, holds all parts of the plan together. It is for checking, not for a pull request. This file goes before anything is merged into master.

## Commits that are in

| Branch | In |
|---|---|
| `plan-step-1-part-3` | 58edc22 |
| `plan-step-2` | 24c53ba |
| `plan-step-2-programs` | b861f9c |
| `plan-issues` | e3a8b5c |
| `plan-step-3` | 3877c78 |
| `plan-goal-money-and-search` | 205fe5c |
| `plan-step-4` | 86bd07f |
| `plan-step-5`, with the terminal | a238cea |
| `plan-n61-bridge` | 8240b98 |
| `plan-n62-traffic` | d517d0a |

Not in: `plan-n63-approvals` (not finished), `plan-n64-security` (next), 217 (has a fault). `plan-n64-security-unrestricted` never comes in. Each branch keeps its own `HANDOVER.md`; none is here.

## Changed while joining

Each merge says in its message how it was resolved. These repairs are not on the branches yet:

| What | For |
|---|---|
| `Named` and `Asks` (goals) and `Apart` (window) dropped the question for a password | goals |
| A question for a password waited behind an open offer (`OneAtATime::secret`) | tools |
| The bridge finds a database on the user's own server. `named.rs` opens no link to another computer, and `by_name` leaves out what is only guessed from `..` | bridge |
| The clearance takes both ways to find names with spaces | issues, bridge |
| Checks in `plugins/own-tools/tests/own_tools.rs`: the call stands after the script | tools |

## Links

| Link | State | Test, or who has it |
|---|---|---|
| Each plugin is used by a program | **fails**: `containers`, `failover` | `each_plugin_is_of_use_in_a_program` in programs/misan/tests/together.rs. Step 4 |
| Wrappers around `Approver` pass on everything | passes, by the source | `whoever_stands_before_the_user_passes_on_all_that_is_asked`, same file. None yet with a worker that gets a password typed |
| One budget for a goal | main agent, planner, workers, helper, judge: **unsteady**, see below. Tool maker and failover: no test | `all_agents_draw_from_one_budget`. Goals, tools, step 4 |
| A recorded request is evidence of a goal | no test yet | traffic, goals |
| Security testing runs as a goal | not joined yet | security |
| Workers use own tools, added servers and the terminal | built in, no test yet. Whether a yes of the main session holds for workers is open with the developer | tools, goals |
| Each decision is in the approval history | not joined yet | N63 |
| One way to search a goal | no test across parts yet | bridge, money and search |
| Clearance and local models only hold everywhere | no test across parts yet | each |
| A worker runs in a container | not built in yet | step 4 |
| One place for all containers | no test yet | step 4, security |
| Requests from a worker's container are recorded | no test yet | step 4, traffic |
| Databases of any age end with the same tables | no test yet | here |
| All can be used in `misan` and `misan-assistant` | goals only in `misan` in these commits | goals |

## Known failures

- `all_agents_draw_from_one_budget` and `agents_that_ask_at_the_same_time_do_not_pass_the_budget_together`: now and then more is counted than was used, seen only under load (the second one in 3 of 48 runs). It never counted too little where the numbers were seen. Goals.
- `the_user_hears_of_it_also_if_the_turn_is_stopped_just_then` in plugins/budget: once, not in 8 runs alone. Money.

Nothing here ran on Windows, macOS or with a real model.
