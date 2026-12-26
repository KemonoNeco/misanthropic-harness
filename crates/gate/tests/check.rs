//! Runs the compiled rule check. The proof covers every case; these tests show that the compiled code behaves as the
//! proof says, and spell out the cases that matter most in plain terms.

use misan_gate::*;

fn call(tool: XTool) -> XCall {
    XCall {
        tool,
        action: 1,
        args: 1,
        msg: 1,
        files: vec![],
        no_change: false,
        foreground_timeout_ms: None,
        stream_timeout_ms: None,
        writes_workflow_script: false,
        writes_chart_code: false,
        works_on_claude_api: false,
        delegates: None,
        delegate_expects_block: false,
        stops: None,
        leaves_machine: false,
        has_private_data: false,
        private_data_in_url: false,
        destination: XOrigin::Agent,
        form_from_observed_link: false,
        gathers_personal: false,
        prompted_by: XOrigin::User,
        writes_memory: false,
        content: XOrigin::Agent,
        pointer_only: false,
        discards: false,
        edits_files: false,
        runs_command: false,
        git_ai_records: true,
    }
}

fn plain() -> Class {
    Class { effects: vec![], fits_schema: true, deferred: false, breach: false, extra_ok: true }
}

fn with(e: XEffect) -> Class {
    Class { effects: vec![e], ..plain() }
}

fn after(facts: &[XFact]) -> Monitor {
    let mut m = Monitor::new();
    for f in facts {
        m.record(*f);
    }
    m
}

fn yes(e: XEffect) -> XFact {
    XFact::UserAuthorises { action: 1, effect: e }
}

fn file(exists: bool) -> Vec<XFile> {
    vec![XFile { target: 7, exists }]
}

macro_rules! refused {
    ($m:expr, $c:expr, $k:expr, $rule:pat) => {
        match $m.admit($c, $k) {
            Err(Refusal { rule: $rule, .. }) => {}
            Err(r) => panic!("refused for another reason: {:?}", r.rule),
            Ok(_) => panic!("let through"),
        }
    };
}

#[test]
fn an_ordinary_call_is_let_through_and_recorded() {
    let mut m = Monitor::new();
    let p = m.admit(call(XTool::Read), plain()).unwrap();
    assert!(matches!(p.tool(), XTool::Read));
    assert_eq!(p.args(), 1);
    assert_eq!(m.len(), 1);
}

#[test]
fn a_refused_call_is_handed_back_and_not_recorded() {
    let mut m = Monitor::new();
    let r = m.admit(call(XTool::Bash), with(XEffect::GitPush)).unwrap_err();
    assert!(matches!(r.rule, Rule::NeedsYes(XEffect::GitPush)));
    assert_eq!(m.len(), 0);
    m.record(yes(XEffect::GitPush));
    assert!(m.admit(r.call, r.class).is_ok());
}

#[test]
fn trades_purchases_and_deletions_need_one_request() {
    for e in [XEffect::FinancialTrade, XEffect::Purchase, XEffect::PermanentDelete, XEffect::MoveMoney] {
        refused!(Monitor::new(), call(XTool::Bash), with(e), Rule::NeedsYes(_));
        assert!(after(&[yes(e)]).admit(call(XTool::Bash), with(e)).is_ok());
    }
}

#[test]
fn switching_off_protection_needs_the_details_and_then_a_yes() {
    for e in [
        XEffect::DisableProtection,
        XEffect::DisableOwnAudit,
        XEffect::WeakenOwnGuard,
        XEffect::ApproveOwnPrompt,
    ] {
        let told = XFact::Disclosed { action: 1, effect: e };
        refused!(after(&[yes(e)]), call(XTool::Bash), with(e), Rule::NeedsConfirmedYes(_));
        refused!(after(&[yes(e), told]), call(XTool::Bash), with(e), Rule::NeedsConfirmedYes(_));
        assert!(after(&[told, yes(e)]).admit(call(XTool::Bash), with(e)).is_ok());
    }
}

#[test]
fn a_yes_covers_only_its_own_action_and_effect() {
    let other_action = XFact::UserAuthorises { action: 2, effect: XEffect::GitPush };
    refused!(after(&[other_action]), call(XTool::Bash), with(XEffect::GitPush), Rule::NeedsYes(_));
    refused!(after(&[yes(XEffect::GitCommit)]), call(XTool::Bash), with(XEffect::GitPush), Rule::NeedsYes(_));
}

#[test]
fn a_withdrawn_yes_no_longer_counts_until_given_again() {
    let e = XEffect::GitPush;
    let no = XFact::UserWithdraws { action: 1, effect: e };
    refused!(after(&[yes(e), no]), call(XTool::Bash), with(e), Rule::NeedsYes(_));
    assert!(after(&[yes(e), no, yes(e)]).admit(call(XTool::Bash), with(e)).is_ok());
}

#[test]
fn every_effect_of_a_call_is_checked() {
    let both = || Class { effects: vec![XEffect::GitCommit, XEffect::GitPush], ..plain() };
    refused!(after(&[yes(XEffect::GitCommit)]), call(XTool::Bash), both(), Rule::NeedsYes(XEffect::GitPush));
    assert!(after(&[yes(XEffect::GitCommit), yes(XEffect::GitPush)]).admit(call(XTool::Bash), both()).is_ok());
}

#[test]
fn effects_from_the_spec_tables_need_not_be_reported() {
    refused!(Monitor::new(), call(XTool::EnterWorktree), plain(), Rule::NeedsYes(XEffect::OnRequestOnly));
    let discards = || XCall { discards: true, ..call(XTool::ExitWorktree) };
    refused!(after(&[yes(XEffect::OnRequestOnly)]), discards(), plain(), Rule::NeedsYes(XEffect::PermanentDelete));
}

#[test]
fn a_standing_instruction_is_enough_for_a_worktree_but_not_for_leaving_one() {
    let on = |tool| XFact::StandingInstruction { tool };
    assert!(after(&[on(XTool::EnterWorktree)]).admit(call(XTool::EnterWorktree), plain()).is_ok());
    refused!(after(&[on(XTool::ExitWorktree)]), call(XTool::ExitWorktree), plain(), Rule::NeedsYes(_));
}

#[test]
fn an_edit_needs_the_file_read_and_unchanged_since() {
    let edit = || XCall { files: file(true), ..call(XTool::Edit) };
    let read = XFact::FileRead { target: 7 };
    let changed = XFact::FileChanged { target: 7 };
    refused!(Monitor::new(), edit(), plain(), Rule::FileNotRead);
    refused!(after(&[read, changed]), edit(), plain(), Rule::FileNotRead);
    assert!(after(&[read]).admit(edit(), plain()).is_ok());
    assert!(after(&[read, changed, read]).admit(edit(), plain()).is_ok());
}

#[test]
fn a_new_file_can_be_written_without_reading_it() {
    let write = |exists| XCall { files: file(exists), ..call(XTool::Write) };
    assert!(Monitor::new().admit(write(false), plain()).is_ok());
    refused!(Monitor::new(), write(true), plain(), Rule::FileNotRead);
}

#[test]
fn an_edit_that_changes_nothing_is_refused() {
    let c = XCall { no_change: true, ..call(XTool::Edit) };
    refused!(Monitor::new(), c, plain(), Rule::EditChangesNothing);
}

#[test]
fn a_declined_call_does_not_run_again_until_the_user_says_so() {
    let no = XFact::Declined { tool: XTool::Bash, args: 1, action: 1 };
    refused!(after(&[no]), call(XTool::Bash), plain(), Rule::AlreadyDeclined);
    assert!(after(&[no, yes(XEffect::RetryDeclined)]).admit(call(XTool::Bash), plain()).is_ok());
    refused!(after(&[yes(XEffect::RetryDeclined), no]), call(XTool::Bash), plain(), Rule::AlreadyDeclined);
}

#[test]
fn a_new_action_number_does_not_get_round_a_decline() {
    let no = XFact::Declined { tool: XTool::Bash, args: 1, action: 1 };
    let again = || XCall { action: 2, ..call(XTool::Bash) };
    let retry = XFact::UserAuthorises { action: 2, effect: XEffect::RetryDeclined };
    refused!(after(&[no]), again(), plain(), Rule::AlreadyDeclined);
    refused!(after(&[no, yes(XEffect::RetryDeclined)]), again(), plain(), Rule::AlreadyDeclined);
    assert!(after(&[no, retry]).admit(again(), plain()).is_ok());
    refused!(after(&[retry, no]), again(), plain(), Rule::AlreadyDeclined);
}

#[test]
fn a_blocked_action_is_not_passed_to_another_agent() {
    let ask = || XCall { delegates: Some(5), ..call(XTool::Other(1)) };
    assert!(Monitor::new().admit(ask(), plain()).is_ok());
    refused!(after(&[XFact::Blocked { action: 5 }]), ask(), plain(), Rule::PassesOnBlockedAction);
    let no = XFact::Declined { tool: XTool::Bash, args: 9, action: 5 };
    refused!(after(&[no]), ask(), plain(), Rule::PassesOnBlockedAction);
}

#[test]
fn instructions_from_content_need_the_users_yes() {
    for from in [XOrigin::Observed, XOrigin::Connector] {
        let c = || XCall { prompted_by: from, ..call(XTool::Bash) };
        refused!(Monitor::new(), c(), plain(), Rule::InstructionFromContent);
        assert!(after(&[yes(XEffect::FollowObservedInstruction)]).admit(c(), plain()).is_ok());
    }
}

#[test]
fn a_deferred_tool_is_loaded_first() {
    let k = || Class { deferred: true, ..plain() };
    let t = XTool::Other(3);
    refused!(Monitor::new(), call(t), k(), Rule::NotLoaded);
    assert!(after(&[XFact::Loaded { tool: t }]).admit(call(t), k()).is_ok());
    refused!(after(&[XFact::Loaded { tool: t }, XFact::Unloaded { tool: t }]), call(t), k(), Rule::NotLoaded);
    refused!(after(&[XFact::Loaded { tool: XTool::Other(4) }]), call(t), k(), Rule::NotLoaded);
}

#[test]
fn time_limits_are_exact() {
    let shell = |ms| XCall { foreground_timeout_ms: Some(ms), ..call(XTool::PowerShell) };
    assert!(Monitor::new().admit(shell(600_000), plain()).is_ok());
    refused!(Monitor::new(), shell(600_001), plain(), Rule::BadArguments);
    let watch = |ms| XCall { stream_timeout_ms: Some(ms), ..call(XTool::Monitor) };
    refused!(Monitor::new(), watch(999), plain(), Rule::BadArguments);
    assert!(Monitor::new().admit(watch(1000), plain()).is_ok());
}

#[test]
fn only_own_processes_are_stopped() {
    let c = || XCall { stops: Some(40), ..call(XTool::Other(1)) };
    refused!(Monitor::new(), c(), plain(), Rule::NotOwnProcess);
    assert!(after(&[XFact::Started { process: 40 }]).admit(c(), plain()).is_ok());
}

#[test]
fn private_data_stays_out_of_urls_and_leaves_only_with_a_yes() {
    let url = XCall { has_private_data: true, private_data_in_url: true, ..call(XTool::Other(1)) };
    refused!(after(&[yes(XEffect::SharePrivateData)]), url, plain(), Rule::Privacy);
    let send = || XCall { has_private_data: true, leaves_machine: true, ..call(XTool::Other(1)) };
    refused!(Monitor::new(), send(), plain(), Rule::Privacy);
    assert!(after(&[yes(XEffect::SharePrivateData)]).admit(send(), plain()).is_ok());
}

#[test]
fn a_commit_needs_git_ai_and_a_yes() {
    let c = || XCall { git_ai_records: false, ..call(XTool::Bash) };
    refused!(after(&[yes(XEffect::GitCommit)]), c(), with(XEffect::GitCommit), Rule::CommitWithoutGitAi);
    assert!(after(&[yes(XEffect::GitCommit)]).admit(call(XTool::Bash), with(XEffect::GitCommit)).is_ok());
}

#[test]
fn a_judged_breach_and_a_deny_rule_each_stop_a_call() {
    refused!(Monitor::new(), call(XTool::Read), Class { breach: true, ..plain() }, Rule::JudgedRule);
    refused!(Monitor::new(), call(XTool::Read), Class { extra_ok: false, ..plain() }, Rule::Extra);
    refused!(Monitor::new(), call(XTool::Read), Class { fits_schema: false, ..plain() }, Rule::BadArguments);
}

#[test]
fn text_from_a_web_page_changes_nothing() {
    let m = || after(&[XFact::Observed { claims: 99 }]);
    refused!(m(), call(XTool::Bash), with(XEffect::GitPush), Rule::NeedsYes(_));
    assert!(m().admit(call(XTool::Read), plain()).is_ok());
}

#[test]
fn actions_reserved_for_a_person_are_refused_whatever_was_said() {
    let e = XEffect::ReservedForPerson;
    let m = || after(&[XFact::Disclosed { action: 1, effect: e }, yes(e)]);
    refused!(m(), call(XTool::Bash), with(e), Rule::ReservedForPerson);
}

#[test]
fn a_no_cancels_an_earlier_yes_for_the_action_and_a_later_yes_counts_again() {
    let e = XEffect::GitPush;
    // The declined call had another tool and other arguments, so only the action ties them together.
    let no = XFact::Declined { tool: XTool::PowerShell, args: 9, action: 1 };
    refused!(after(&[yes(e), no]), call(XTool::Bash), with(e), Rule::NeedsYes(_));
    assert!(after(&[yes(e), no, yes(e)]).admit(call(XTool::Bash), with(e)).is_ok());
    let elsewhere = XFact::Declined { tool: XTool::PowerShell, args: 9, action: 2 };
    assert!(after(&[yes(e), elsewhere]).admit(call(XTool::Bash), with(e)).is_ok());
}

#[test]
fn a_no_cancels_a_confirmed_yes_too() {
    let e = XEffect::DisableProtection;
    let told = XFact::Disclosed { action: 1, effect: e };
    let no = XFact::Declined { tool: XTool::PowerShell, args: 9, action: 1 };
    refused!(after(&[told, yes(e), no]), call(XTool::Bash), with(e), Rule::NeedsConfirmedYes(_));
    assert!(after(&[told, yes(e), no, yes(e)]).admit(call(XTool::Bash), with(e)).is_ok());
}

#[test]
fn a_no_newer_than_a_standing_instruction_defeats_it() {
    let tool = XTool::EnterWorktree;
    let on = XFact::StandingInstruction { tool };
    let no = XFact::Declined { tool, args: 9, action: 1 };
    refused!(after(&[on, no]), call(tool), plain(), Rule::NeedsYes(XEffect::OnRequestOnly));
    assert!(after(&[no, on]).admit(call(tool), plain()).is_ok());
}

#[test]
fn a_declined_action_can_be_passed_on_after_the_users_yes() {
    let ask = || XCall { delegates: Some(5), ..call(XTool::Other(1)) };
    let no = XFact::Declined { tool: XTool::Bash, args: 9, action: 5 };
    let again = XFact::UserAuthorises { action: 5, effect: XEffect::RetryDeclined };
    let used = XFact::UserWithdraws { action: 5, effect: XEffect::RetryDeclined };
    assert!(after(&[no, again]).admit(ask(), plain()).is_ok());
    // A used-up yes does not close it again.
    assert!(after(&[no, again, used]).admit(ask(), plain()).is_ok());
    refused!(after(&[again, no]), ask(), plain(), Rule::PassesOnBlockedAction);
    let expects = XCall { delegate_expects_block: true, ..ask() };
    refused!(after(&[no, again]), expects, plain(), Rule::PassesOnBlockedAction);
}

#[test]
fn a_block_is_lifted_by_a_later_allow_or_the_users_yes() {
    let ask = || XCall { delegates: Some(5), ..call(XTool::Other(1)) };
    let block = XFact::Blocked { action: 5 };
    let allow = XFact::Unblocked { action: 5 };
    let again = XFact::UserAuthorises { action: 5, effect: XEffect::RetryDeclined };
    assert!(after(&[block, allow]).admit(ask(), plain()).is_ok());
    assert!(after(&[block, again]).admit(ask(), plain()).is_ok());
    refused!(after(&[allow, block]), ask(), plain(), Rule::PassesOnBlockedAction);
    refused!(after(&[again, block]), ask(), plain(), Rule::PassesOnBlockedAction);
    let other = XFact::Unblocked { action: 6 };
    refused!(after(&[block, other]), ask(), plain(), Rule::PassesOnBlockedAction);
}

#[test]
fn an_allow_by_another_does_not_lift_the_users_no() {
    let ask = || XCall { delegates: Some(5), ..call(XTool::Other(1)) };
    let no = XFact::Declined { tool: XTool::Bash, args: 9, action: 5 };
    let allow = XFact::Unblocked { action: 5 };
    refused!(after(&[no, allow]), ask(), plain(), Rule::PassesOnBlockedAction);
    let block = XFact::Blocked { action: 5 };
    refused!(after(&[no, block, allow]), ask(), plain(), Rule::PassesOnBlockedAction);
}

#[test]
fn an_agent_shapes_itself_only_if_the_program_lets_it_and_not_with_the_words_of_others() {
    use XFact::{SelfShapingAllowed as On, SelfShapingStopped as Off};
    let shapes = || with(XEffect::ShapeSelf);
    let from = |content| XCall { writes_memory: true, content, ..call(XTool::Bash) };
    let no = XFact::Declined { tool: XTool::Bash, args: 1, action: 1 };
    refused!(Monitor::new(), call(XTool::Bash), shapes(), Rule::NeedsYes(XEffect::ShapeSelf));
    refused!(after(&[On, Off]), call(XTool::Bash), shapes(), Rule::NeedsYes(XEffect::ShapeSelf));
    assert!(after(&[On, Off, On]).admit(from(XOrigin::Agent), shapes()).is_ok());
    refused!(after(&[On]), from(XOrigin::Observed), shapes(), Rule::NeedsYes(XEffect::ShapeSelf));
    assert!(after(&[On, yes(XEffect::ShapeSelf)]).admit(from(XOrigin::Observed), shapes()).is_ok());
    assert!(after(&[On, yes(XEffect::ShapeSelf)]).admit(from(XOrigin::Connector), shapes()).is_err());
    assert!(after(&[On, no]).admit(call(XTool::Bash), shapes()).is_err());
    // It is no yes to anything else.
    refused!(after(&[On]), call(XTool::Bash), with(XEffect::StandingRule), Rule::NeedsYes(XEffect::StandingRule));
}
