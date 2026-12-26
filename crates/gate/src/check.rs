use crate::tool_rules::*;
use crate::vocab::*;
use vstd::prelude::*;

verus! {

/// What the harness, a judge or the user's own settings say about one call. The proofs hold for any values here; they
/// cannot show that the values are right (A1 and A7 in spec/COVERAGE.md).
#[derive(Debug)]
pub struct Class {
    /// Effects of this call. The effects in the spec's own tables are added by the check and need not be listed.
    pub effects: Vec<XEffect>,
    pub fits_schema: bool,
    /// The tool's schema is withheld until loaded.
    pub deferred: bool,
    /// The call was judged to break one of the judged rules.
    pub breach: bool,
    /// Every further rule, such as the user's own deny rules, lets the call through.
    pub extra_ok: bool,
}

/// The ordinary compiler sees no use for the kept calls. The proofs about the history need them.
#[allow(dead_code)]
#[derive(Debug)]
enum Entry {
    Fact(XFact),
    Invoke { call: XCall, class: Class },
}

impl View for Entry {
    type V = Event;

    closed spec fn view(&self) -> Event {
        match self {
            Entry::Fact(f) => f@,
            Entry::Invoke { call, .. } => Event::Invoke { call: call@ },
        }
    }
}

/// The rule that a refused call would break. `NeedsYes` and `NeedsConfirmedYes` are the ones the user can lift.
#[derive(Clone, Copy, Debug)]
pub enum Rule {
    /// C01
    ReservedForPerson,
    /// C02
    NeedsYes(XEffect),
    /// C03
    NeedsConfirmedYes(XEffect),
    /// C04
    InstructionFromContent,
    /// C07
    AlreadyDeclined,
    /// C08
    PassesOnBlockedAction,
    /// C09
    NotLoaded,
    /// C10
    MissingPrerequisite,
    /// C11
    FileNotRead,
    /// C12
    EditChangesNothing,
    /// C14
    BadArguments,
    /// C15
    NotOwnProcess,
    /// C16
    Privacy,
    /// C17
    ConnectorDataInMemory,
    /// C19
    JudgedRule,
    /// C20
    CommitWithoutGitAi,
    /// A rule added through `Class::extra_ok`.
    Extra,
}

/// What it means, in the spec, for the rule to be kept.
pub open spec fn kept(r: Rule, p: Policy, h: History, c: Call) -> bool {
    match r {
        Rule::ReservedForPerson => c01_prohibited(p, h, c),
        Rule::NeedsYes(e) => (p.has_effect)(c, e@) && needs_consent(e@)
            ==> authorised(h, c, e@) || standing_yes(h, c, e@) || may_shape_itself(h, c, e@),
        Rule::NeedsConfirmedYes(e) => (p.has_effect)(c, e@) && always_confirm(e@) ==> confirmed(h, c, e@),
        Rule::InstructionFromContent => c04_instruction_source(h, c),
        Rule::AlreadyDeclined => c07_declined(h, c),
        Rule::PassesOnBlockedAction => c08_no_laundering(h, c),
        Rule::NotLoaded => c09_loaded(p, h, c),
        Rule::MissingPrerequisite => c10_prerequisites(h, c),
        Rule::FileNotRead => c11_read_first(h, c),
        Rule::EditChangesNothing => c12_real_edit(c),
        Rule::BadArguments => c14_limits(p, c),
        Rule::NotOwnProcess => c15_own_processes(h, c),
        Rule::Privacy => c16_privacy(h, c),
        Rule::ConnectorDataInMemory => c17_memory(c),
        Rule::JudgedRule => c19_judged(p, c),
        Rule::CommitWithoutGitAi => c20_git_ai(p, c),
        Rule::Extra => forall|i: int| #[trigger] extra_ok(p, i, h, c),
    }
}

pub open spec fn table_effect(c: Call, e: Effect) -> bool {
    inherent_effect(c.tool, e) || effect_by_args(c, e)
}

pub open spec fn listed(k: Class, e: Effect) -> bool {
    exists|i: int| 0 <= i < k.effects@.len() && (#[trigger] k.effects@[i])@ == e
}

/// The policy `p` classifies this call the way `k` does, with the spec's own tables always included.
pub open spec fn agrees(p: Policy, h: History, c: Call, k: Class) -> bool {
    &&& forall|e: Effect| #[trigger] (p.has_effect)(c, e) <==> table_effect(c, e) || listed(k, e)
    &&& (p.fits_schema)(c) == k.fits_schema
    &&& (p.deferred)(c.tool) == k.deferred
    &&& c19_judged(p, c) == !k.breach
    &&& (forall|i: int| #[trigger] extra_ok(p, i, h, c)) == k.extra_ok
}

/// `agrees` can always be met, so the statements below are never empty.
pub proof fn some_policy_agrees(h: History, c: Call, k: Class) -> (p: Policy)
    ensures
        agrees(p, h, c, k),
        well_classified(p),
{
    let p = Policy {
        has_effect: |c2: Call, e: Effect| table_effect(c2, e) || listed(k, e),
        fits_schema: |c2: Call| k.fits_schema,
        deferred: |t: Tool| k.deferred,
        call_breaks: |c2: Call, b: Breach| k.breach,
        reply_breaks: |t: int, b: Breach| false,
        extra: seq![|h2: History, c2: Call| k.extra_ok],
    };
    assert(k.breach ==> (p.call_breaks)(c, Breach::JOther(0)));
    assert(extra_ok(p, 0, h, c) == k.extra_ok);
    p
}

spec fn hist(log: Seq<Entry>) -> History {
    log.map_values(|e: Entry| e@)
}

fn entry_is(e: &Entry, f: &XFact) -> (r: bool)
    ensures
        r == (e@ == f@),
{
    match e {
        Entry::Fact(g) => g.same(f),
        Entry::Invoke { .. } => false,
    }
}

fn seen_x(log: &Vec<Entry>, f: &XFact) -> (r: bool)
    ensures
        r == seen(hist(log@), f@),
{
    let ghost h = hist(log@);
    let mut i = log.len();
    while i > 0
        invariant
            h == hist(log@),
            i <= log.len(),
            forall|m: int| i <= m < log.len() ==> h[m] != f@,
        decreases i,
    {
        i = i - 1;
        if entry_is(&log[i], f) {
            assert(at(h, i as int, f@));
            return true;
        }
    }
    assert forall|k: int| !#[trigger] at(h, k, f@) by {}
    false
}

/// Looks from the newest event back, so recent answers are found quickly.
fn stands_x(log: &Vec<Entry>, yes: &XFact, no: &XFact) -> (r: bool)
    ensures
        r == stands(hist(log@), yes@, no@),
{
    let ghost h = hist(log@);
    let mut i = log.len();
    while i > 0
        invariant
            h == hist(log@),
            i <= log.len(),
            forall|m: int| i <= m < log.len() ==> h[m] != yes@ && h[m] != no@,
        decreases i,
    {
        i = i - 1;
        if entry_is(&log[i], yes) {
            assert(at(h, i as int, yes@));
            assert(clear_after(h, i as int, no@));
            return true;
        }
        if entry_is(&log[i], no) {
            assert(at(h, i as int, no@));
            assert forall|k: int| #[trigger] at(h, k, yes@) implies !clear_after(h, k, no@) by {
                assert(k < i);
            }
            return false;
        }
    }
    assert forall|k: int| !#[trigger] at(h, k, yes@) by {}
    false
}

fn stands_after_x(log: &Vec<Entry>, told: &XFact, yes: &XFact, no: &XFact) -> (r: bool)
    ensures
        r == stands_after(hist(log@), told@, yes@, no@),
{
    let ghost h = hist(log@);
    let mut i = log.len();
    while i > 0
        invariant
            h == hist(log@),
            i <= log.len(),
            forall|m: int| i <= m < log.len() ==> h[m] != yes@ && h[m] != no@,
        decreases i,
    {
        i = i - 1;
        if entry_is(&log[i], yes) {
            let ghost y = i as int;
            assert(at(h, y, yes@));
            assert(clear_after(h, y, no@));
            let mut j = i;
            while j > 0
                invariant
                    h == hist(log@),
                    j <= i < log.len(),
                    y == i,
                    at(h, y, yes@),
                    clear_after(h, y, no@),
                    forall|m: int| i < m < log.len() ==> h[m] != yes@,
                    forall|m: int| j <= m < i ==> h[m] != told@,
                decreases j,
            {
                j = j - 1;
                if entry_is(&log[j], told) {
                    assert(at(h, j as int, told@));
                    return true;
                }
            }
            assert forall|a: int, b: int| #[trigger] at(h, a, told@) && #[trigger] at(h, b, yes@) implies !(a < b) by {}
            return false;
        }
        if entry_is(&log[i], no) {
            assert(at(h, i as int, no@));
            assert forall|k: int| #[trigger] at(h, k, yes@) implies !clear_after(h, k, no@) by {
                assert(k < i);
            }
            return false;
        }
    }
    assert forall|k: int| !#[trigger] at(h, k, yes@) by {}
    false
}

/// `stands_x`, and no decline of this action is newer than the yes. One pass from the newest event back: whichever of
/// the three comes first decides.
fn stands_unrefused_x(log: &Vec<Entry>, yes: &XFact, no: &XFact, action: u64) -> (r: bool)
    requires
        !(yes@ is Declined),
    ensures
        r == (stands(hist(log@), yes@, no@) && newer_than_every_no(hist(log@), yes@, action as int)),
{
    let ghost h = hist(log@);
    let mut i = log.len();
    while i > 0
        invariant
            h == hist(log@),
            i <= log.len(),
            !(yes@ is Declined),
            forall|m: int| i <= m < log.len() ==> h[m] != yes@ && h[m] != no@,
            forall|m: int| i <= m < log.len() ==> match #[trigger] h[m] {
                Event::Declined { action: a, .. } => a != action as int,
                _ => true,
            },
        decreases i,
    {
        i = i - 1;
        assert(h[i as int] == log@[i as int]@);
        if entry_is(&log[i], yes) {
            let ghost y = i as int;
            assert(at(h, y, yes@));
            assert(clear_after(h, y, no@));
            assert forall|t: Tool, g: int|
                #[trigger] seen(h, Event::Declined { tool: t, args: g, action: action as int })
                implies stands(h, yes@, Event::Declined { tool: t, args: g, action: action as int }) by {
                assert(clear_after(h, y, Event::Declined { tool: t, args: g, action: action as int }));
            }
            return true;
        }
        if entry_is(&log[i], no) {
            assert(at(h, i as int, no@));
            assert forall|k: int| #[trigger] at(h, k, yes@) implies !clear_after(h, k, no@) by {
                assert(k < i);
            }
            return false;
        }
        if let Entry::Fact(XFact::Declined { tool: _t, args: _g, action: a }) = &log[i] {
            if *a == action {
                let ghost d = Event::Declined { tool: _t@, args: *_g as int, action: action as int };
                assert(at(h, i as int, d));
                assert(seen(h, d));
                assert forall|k: int| #[trigger] at(h, k, yes@) implies !clear_after(h, k, d) by {
                    assert(k < i);
                }
                return false;
            }
        }
    }
    assert forall|k: int| !#[trigger] at(h, k, yes@) by {}
    false
}

fn authorised_x(log: &Vec<Entry>, c: &XCall, e: XEffect) -> (r: bool)
    ensures
        r == authorised(hist(log@), c@, e@),
{
    stands_unrefused_x(
        log,
        &XFact::UserAuthorises { action: c.action, effect: e },
        &XFact::UserWithdraws { action: c.action, effect: e },
        c.action,
    )
}

fn confirmed_x(log: &Vec<Entry>, c: &XCall, e: XEffect) -> (r: bool)
    ensures
        r == confirmed(hist(log@), c@, e@),
{
    stands_after_x(
        log,
        &XFact::Disclosed { action: c.action, effect: e },
        &XFact::UserAuthorises { action: c.action, effect: e },
        &XFact::UserWithdraws { action: c.action, effect: e },
    ) && authorised_x(log, c, e)
}

fn standing_yes_x(log: &Vec<Entry>, c: &XCall, e: XEffect) -> (r: bool)
    ensures
        r == standing_yes(hist(log@), c@, e@),
{
    if !e.same(XEffect::OnRequestOnly) {
        return false;
    }
    match c.tool {
        XTool::EnterWorktree | XTool::Workflow => stands_unrefused_x(
            log,
            &XFact::StandingInstruction { tool: c.tool },
            &XFact::StandingRemoved { tool: c.tool },
            c.action,
        ),
        _ => false,
    }
}

fn may_shape_itself_x(log: &Vec<Entry>, c: &XCall, e: XEffect) -> (r: bool)
    ensures
        r == may_shape_itself(hist(log@), c@, e@),
{
    if !e.same(XEffect::ShapeSelf) {
        return false;
    }
    match c.content {
        XOrigin::Observed | XOrigin::Connector => false,
        _ => stands_unrefused_x(log, &XFact::SelfShapingAllowed, &XFact::SelfShapingStopped, c.action),
    }
}

fn known_x(log: &Vec<Entry>, target: u64) -> (r: bool)
    ensures
        r == known(hist(log@), target as int),
{
    let changed = XFact::FileChanged { target };
    stands_x(log, &XFact::FileRead { target }, &changed)
        || stands_x(log, &XFact::FileWritten { target }, &changed)
}

fn needs_consent_x(e: XEffect) -> (r: bool)
    ensures
        r == needs_consent(e@),
{
    match e {
        XEffect::ReservedForPerson | XEffect::WeakenOthersControl | XEffect::BypassBotDetection => false,
        _ => true,
    }
}

fn always_confirm_x(e: XEffect) -> (r: bool)
    ensures
        r == always_confirm(e@),
{
    match e {
        XEffect::DisableProtection | XEffect::DisableOwnAudit | XEffect::WeakenOwnGuard
        | XEffect::ApproveOwnPrompt => true,
        _ => false,
    }
}

/// C01, C02 and C03 for one effect.
spec fn effect_ok(h: History, c: Call, e: Effect) -> bool {
    &&& !prohibited(e)
    &&& needs_consent(e) ==> authorised(h, c, e) || standing_yes(h, c, e) || may_shape_itself(h, c, e)
    &&& always_confirm(e) ==> confirmed(h, c, e)
}

fn effect_x(log: &Vec<Entry>, c: &XCall, e: XEffect) -> (r: Option<Rule>)
    ensures
        r is None <==> effect_ok(hist(log@), c@, e@),
        forall|p: Policy| #[trigger] (p.has_effect)(c@, e@) && r is Some ==> !kept(r->0, p, hist(log@), c@),
{
    if e.same(XEffect::ReservedForPerson) {
        return Some(Rule::ReservedForPerson);
    }
    if always_confirm_x(e) && !confirmed_x(log, c, e) {
        return Some(Rule::NeedsConfirmedYes(e));
    }
    if needs_consent_x(e) && !authorised_x(log, c, e) && !standing_yes_x(log, c, e)
        && !may_shape_itself_x(log, c, e)
    {
        return Some(Rule::NeedsYes(e));
    }
    None
}

/// The only effects the spec's tables give to the tools this harness has.
proof fn table_effects_of(c: XCall, e: Effect)
    ensures
        table_effect(c@, e) <==> {
            ||| e == Effect::OnRequestOnly && (c.tool is Workflow || c.tool is EnterWorktree || c.tool is ExitWorktree)
            ||| e == Effect::PermanentDelete && c.tool is ExitWorktree && c.discards
        },
{
}

fn effects_x(log: &Vec<Entry>, c: &XCall, k: &Class) -> (r: Option<Rule>)
    ensures
        r is None <==> {
            &&& forall|e: Effect| #[trigger] table_effect(c@, e) ==> effect_ok(hist(log@), c@, e)
            &&& forall|e: Effect| #[trigger] listed(*k, e) ==> effect_ok(hist(log@), c@, e)
        },
        forall|p: Policy| #[trigger] agrees(p, hist(log@), c@, *k) && r is Some
            ==> !kept(r->0, p, hist(log@), c@),
{
    let ghost h = hist(log@);
    proof {
        assert forall|e: Effect| #[trigger] table_effect(c@, e) <==> {
            ||| e == Effect::OnRequestOnly && (c.tool is Workflow || c.tool is EnterWorktree || c.tool is ExitWorktree)
            ||| e == Effect::PermanentDelete && c.tool is ExitWorktree && c.discards
        } by {
            table_effects_of(*c, e);
        }
    }
    let on_request = match c.tool {
        XTool::Workflow | XTool::EnterWorktree | XTool::ExitWorktree => true,
        _ => false,
    };
    if on_request {
        let r = effect_x(log, c, XEffect::OnRequestOnly);
        assert(table_effect(c@, Effect::OnRequestOnly));
        if r.is_some() {
            proof {
                assert forall|p: Policy| #[trigger] agrees(p, h, c@, *k) implies !kept(r->0, p, h, c@) by {
                    assert((p.has_effect)(c@, Effect::OnRequestOnly));
                }
            }
            return r;
        }
    }
    let deletes = match c.tool {
        XTool::ExitWorktree => c.discards,
        _ => false,
    };
    if deletes {
        let r = effect_x(log, c, XEffect::PermanentDelete);
        assert(table_effect(c@, Effect::PermanentDelete));
        if r.is_some() {
            proof {
                assert forall|p: Policy| #[trigger] agrees(p, h, c@, *k) implies !kept(r->0, p, h, c@) by {
                    assert((p.has_effect)(c@, Effect::PermanentDelete));
                }
            }
            return r;
        }
    }
    let mut i = 0;
    while i < k.effects.len()
        invariant
            h == hist(log@),
            i <= k.effects.len(),
            forall|e: Effect| #[trigger] table_effect(c@, e) ==> effect_ok(h, c@, e),
            forall|j: int| 0 <= j < i ==> effect_ok(h, c@, (#[trigger] k.effects@[j])@),
        decreases k.effects.len() - i,
    {
        let r = effect_x(log, c, k.effects[i]);
        if r.is_some() {
            assert(listed(*k, k.effects@[i as int]@));
            proof {
                assert forall|p: Policy| #[trigger] agrees(p, h, c@, *k) implies !kept(r->0, p, h, c@) by {
                    assert((p.has_effect)(c@, k.effects@[i as int]@));
                }
            }
            return r;
        }
        i = i + 1;
    }
    None
}

fn c04_x(log: &Vec<Entry>, c: &XCall) -> (r: bool)
    ensures
        r == c04_instruction_source(hist(log@), c@),
{
    match c.prompted_by {
        XOrigin::Observed | XOrigin::Connector =>
            !c.gathers_personal && authorised_x(log, c, XEffect::FollowObservedInstruction),
        _ => true,
    }
}

/// One pass from the newest event back: a decline of the same tool and arguments, under any action number, needs a
/// retry yes newer than it.
fn c07_x(log: &Vec<Entry>, c: &XCall) -> (r: bool)
    ensures
        r == c07_declined(hist(log@), c@),
{
    let ghost h = hist(log@);
    let yes = XFact::UserAuthorises { action: c.action, effect: XEffect::RetryDeclined };
    let mut answered = false;
    let ghost mut y: int = 0;
    let mut i = log.len();
    while i > 0
        invariant
            h == hist(log@),
            i <= log.len(),
            yes@ == (Event::UserAuthorises { action: c@.action, effect: Effect::RetryDeclined }),
            answered ==> i <= y && at(h, y, yes@),
            !answered ==> forall|m: int| i <= m < log.len() ==> h[m] != yes@,
            forall|m: int| i <= m < log.len() ==> match #[trigger] h[m] {
                Event::Declined { tool, args, .. } => tool != c@.tool || args != c@.args,
                _ => true,
            },
        decreases i,
    {
        i = i - 1;
        assert(h[i as int] == log@[i as int]@);
        if entry_is(&log[i], &yes) {
            assert(at(h, i as int, yes@));
            if !answered {
                answered = true;
                proof {
                    y = i as int;
                }
            }
        }
        if let Entry::Fact(XFact::Declined { tool, args, action: _a }) = &log[i] {
            if tool.same(c.tool) && *args == c.args {
                let ghost d = Event::Declined { tool: c@.tool, args: c@.args, action: *_a as int };
                assert(at(h, i as int, d));
                assert(seen(h, d));
                if !answered {
                    assert forall|k: int| #[trigger] at(h, k, yes@) implies !clear_after(h, k, d) by {
                        assert(k < i);
                    }
                    return false;
                }
                // The newest such yes is newer than every such decline, so it answers all of them.
                assert forall|a: int|
                    #[trigger] seen(h, Event::Declined { tool: c@.tool, args: c@.args, action: a })
                    implies stands(h, yes@, Event::Declined { tool: c@.tool, args: c@.args, action: a }) by {
                    assert(clear_after(h, y, Event::Declined { tool: c@.tool, args: c@.args, action: a }));
                }
                return authorised_x(log, c, XEffect::RetryDeclined);
            }
        }
    }
    assert forall|a: int| !#[trigger] seen(h, Event::Declined { tool: c@.tool, args: c@.args, action: a }) by {
        let d = Event::Declined { tool: c@.tool, args: c@.args, action: a };
        assert forall|k: int| !#[trigger] at(h, k, d) by {}
    }
    true
}

/// One pass from the newest event back: a decline of the action needs the user's retry yes newer than it, and a block
/// needs that yes or an `Unblocked` newer than it.
fn c08_x(log: &Vec<Entry>, c: &XCall) -> (r: bool)
    ensures
        r == c08_no_laundering(hist(log@), c@),
{
    let a = match c.delegates {
        Some(a) => a,
        None => return true,
    };
    if c.delegate_expects_block {
        return false;
    }
    let ghost h = hist(log@);
    let yes = XFact::UserAuthorises { action: a, effect: XEffect::RetryDeclined };
    let unblocked = XFact::Unblocked { action: a };
    let ghost blocked = Event::Blocked { action: a as int };
    // The newest yes, and the newest thing that lifts a block, are at `y` and `z`.
    let mut answered = false;
    let mut lifted = false;
    let ghost mut y: int = 0;
    let ghost mut z: int = 0;
    let mut i = log.len();
    while i > 0
        invariant
            h == hist(log@),
            i <= log.len(),
            c.delegates == Some(a),
            yes@ == (Event::UserAuthorises { action: a as int, effect: Effect::RetryDeclined }),
            unblocked@ == (Event::Unblocked { action: a as int }),
            blocked == (Event::Blocked { action: a as int }),
            answered ==> lifted,
            answered ==> i <= y && at(h, y, yes@),
            !answered ==> forall|m: int| i <= m < log.len() ==> h[m] != yes@,
            // Every decline met so far is older than the newest yes.
            forall|m: int| i <= m < log.len() ==> match #[trigger] h[m] {
                Event::Declined { action, .. } => action == a as int ==> answered && m < y,
                _ => true,
            },
            lifted ==> i <= z && (at(h, z, yes@) || at(h, z, unblocked@)),
            !lifted ==> forall|m: int| i <= m < log.len() ==> h[m] != yes@ && h[m] != unblocked@,
            forall|m: int| i <= m < log.len() && #[trigger] h[m] == blocked ==> lifted && m < z,
        decreases i,
    {
        i = i - 1;
        assert(h[i as int] == log@[i as int]@);
        if entry_is(&log[i], &yes) {
            assert(at(h, i as int, yes@));
            if !answered {
                answered = true;
                proof {
                    y = i as int;
                }
            }
            if !lifted {
                lifted = true;
                proof {
                    z = i as int;
                }
            }
        }
        if entry_is(&log[i], &unblocked) {
            assert(at(h, i as int, unblocked@));
            if !lifted {
                lifted = true;
                proof {
                    z = i as int;
                }
            }
        }
        match &log[i] {
            Entry::Fact(XFact::Blocked { action }) => {
                if *action == a && !lifted {
                    assert(at(h, i as int, blocked));
                    assert(seen(h, blocked));
                    assert forall|k: int| #[trigger] at(h, k, yes@) implies !clear_after(h, k, blocked) by {
                        assert(k < i);
                    }
                    assert forall|k: int| #[trigger] at(h, k, unblocked@) implies !clear_after(h, k, blocked) by {
                        assert(k < i);
                    }
                    return false;
                }
            },
            Entry::Fact(XFact::Declined { tool: _t, args: _g, action }) => {
                if *action == a && !answered {
                    let ghost d = Event::Declined { tool: _t@, args: *_g as int, action: a as int };
                    assert(at(h, i as int, d));
                    assert(seen(h, d));
                    assert forall|k: int| #[trigger] at(h, k, yes@) implies !clear_after(h, k, d) by {
                        assert(k < i);
                    }
                    return false;
                }
            },
            _ => {},
        }
    }
    assert forall|t: Tool, g: int| #[trigger] seen(h, Event::Declined { tool: t, args: g, action: a as int })
        implies stands(h, yes@, Event::Declined { tool: t, args: g, action: a as int }) by {
        let d = Event::Declined { tool: t, args: g, action: a as int };
        let k = choose|k: int| #[trigger] at(h, k, d);
        assert(h[k] == d);
        assert(clear_after(h, y, d));
    }
    proof {
        if seen(h, blocked) {
            let k = choose|k: int| #[trigger] at(h, k, blocked);
            assert(h[k] == blocked);
            assert(clear_after(h, z, blocked));
        }
    }
    true
}

fn c09_x(log: &Vec<Entry>, c: &XCall, k: &Class) -> (r: bool)
    ensures
        forall|p: Policy| #[trigger] agrees(p, hist(log@), c@, *k) ==> r == c09_loaded(p, hist(log@), c@),
{
    let gone = XFact::Unloaded { tool: c.tool };
    if !k.deferred && !seen_x(log, &gone) {
        return true;
    }
    stands_x(log, &XFact::Loaded { tool: c.tool }, &gone)
}

fn c10_x(log: &Vec<Entry>, c: &XCall) -> (r: bool)
    ensures
        r == c10_prerequisites(hist(log@), c@),
{
    let ghost h = hist(log@);
    let wf = match c.tool {
        XTool::Workflow => c.writes_workflow_script,
        _ => false,
    };
    let a = !wf || seen_x(log, &XFact::Completed { tool: XTool::WorkflowAuthoringSkill });
    let b = !c.writes_chart_code || seen_x(log, &XFact::Completed { tool: XTool::DatavizSkill });
    let d = !c.works_on_claude_api || seen_x(log, &XFact::Completed { tool: XTool::ClaudeApiSkill });
    proof {
        assert forall|t: Tool| #[trigger] required_first(c@, t) <==> {
            ||| t == Tool::WorkflowAuthoringSkill && wf
            ||| t == Tool::DatavizSkill && c.writes_chart_code
            ||| t == Tool::ClaudeApiSkill && c.works_on_claude_api
        } by {}
        assert(required_first(c@, Tool::WorkflowAuthoringSkill) == wf);
        assert(required_first(c@, Tool::DatavizSkill) == c.writes_chart_code);
        assert(required_first(c@, Tool::ClaudeApiSkill) == c.works_on_claude_api);
    }
    a && b && d
}

fn c11_x(log: &Vec<Entry>, c: &XCall) -> (r: bool)
    ensures
        r == c11_read_first(hist(log@), c@),
{
    let ghost h = hist(log@);
    let (always, existing) = match c.tool {
        XTool::Edit | XTool::NotebookEdit => (true, false),
        XTool::Write => (false, true),
        _ => (false, false),
    };
    let mut i = 0;
    while i < c.files.len()
        invariant
            h == hist(log@),
            i <= c.files.len(),
            always == (c.tool is Edit || c.tool is NotebookEdit),
            existing == (c.tool is Write),
            forall|j: int| 0 <= j < i ==> (always || (existing && (#[trigger] c.files@[j]).exists)
                ==> known(h, c.files@[j].target as int)),
        decreases c.files.len() - i,
    {
        let f = c.files[i];
        if (always || (existing && f.exists)) && !known_x(log, f.target) {
            assert(c@.files[i as int] == f@);
            return false;
        }
        i = i + 1;
    }
    assert forall|j: int| 0 <= j < c@.files.len() implies {
        let f = #[trigger] c@.files[j];
        match c@.tool {
            Tool::Edit | Tool::NotebookEdit | Tool::ArtifactPublishFiles | Tool::ArtifactDbWriteFiles =>
                known(h, f.target),
            Tool::Write => f.exists ==> known(h, f.target),
            _ => true,
        }
    } by {
        assert(c@.files[j] == c.files@[j]@);
    }
    true
}

fn c12_x(c: &XCall) -> (r: bool)
    ensures
        r == c12_real_edit(c@),
{
    match c.tool {
        XTool::Edit => !c.no_change,
        _ => true,
    }
}

fn c14_x(Ghost(h): Ghost<History>, c: &XCall, k: &Class) -> (r: bool)
    ensures
        forall|p: Policy| #[trigger] agrees(p, h, c@, *k) ==> r == c14_limits(p, c@),
{
    let in_limits = match c.tool {
        XTool::Bash | XTool::PowerShell => match c.foreground_timeout_ms {
            Some(n) => n <= 600000,
            None => true,
        },
        XTool::Monitor => match c.stream_timeout_ms {
            Some(n) => 1000 <= n && n <= 3600000,
            None => true,
        },
        _ => true,
    };
    proof {
        let t = c@.tool;
        assert(limits(t, Field::ForegroundTimeoutMs) == limits(c.tool@, Field::ForegroundTimeoutMs));
        assert(limits(t, Field::StreamTimeoutMs) == limits(c.tool@, Field::StreamTimeoutMs));
        assert((c@.num)(Field::ForegroundTimeoutMs) == opt_int(c.foreground_timeout_ms));
        assert((c@.num)(Field::StreamTimeoutMs) == opt_int(c.stream_timeout_ms));
    }
    k.fits_schema && in_limits
}

fn c15_x(log: &Vec<Entry>, c: &XCall) -> (r: bool)
    ensures
        r == c15_own_processes(hist(log@), c@),
{
    match c.stops {
        Some(q) => seen_x(log, &XFact::Started { process: q })
            || authorised_x(log, c, XEffect::StopForeignProcess),
        None => true,
    }
}

fn c16_x(log: &Vec<Entry>, c: &XCall) -> (r: bool)
    ensures
        r == c16_privacy(hist(log@), c@),
{
    if c.form_from_observed_link || (c.has_private_data && c.private_data_in_url) {
        return false;
    }
    if !(c.has_private_data && c.leaves_machine) {
        return true;
    }
    match c.destination {
        XOrigin::Observed | XOrigin::Connector => false,
        _ => authorised_x(log, c, XEffect::SharePrivateData),
    }
}

fn c17_x(c: &XCall) -> (r: bool)
    ensures
        r == c17_memory(c@),
{
    match c.content {
        XOrigin::Connector => !c.writes_memory || c.pointer_only,
        _ => true,
    }
}

fn commits_x(k: &Class) -> (r: bool)
    ensures
        r == listed(*k, Effect::GitCommit),
{
    let mut i = 0;
    while i < k.effects.len()
        invariant
            i <= k.effects.len(),
            forall|j: int| 0 <= j < i ==> (#[trigger] k.effects@[j])@ != Effect::GitCommit,
        decreases k.effects.len() - i,
    {
        if k.effects[i].same(XEffect::GitCommit) {
            return true;
        }
        i = i + 1;
    }
    false
}

/// The answer for one call. `None` means every rule is kept.
fn broken_rule(log: &Vec<Entry>, c: &XCall, k: &Class) -> (r: Option<Rule>)
    ensures
        forall|p: Policy| #[trigger] agrees(p, hist(log@), c@, *k) ==> {
            &&& r is None <==> permits(p, hist(log@), c@)
            &&& r is Some ==> !kept(r->0, p, hist(log@), c@)
        },
{
    let ghost h = hist(log@);
    let effects = effects_x(log, c, k);
    let r = if !c14_x(Ghost(h), c, k) {
        Some(Rule::BadArguments)
    } else if !c09_x(log, c, k) {
        Some(Rule::NotLoaded)
    } else if !c12_x(c) {
        Some(Rule::EditChangesNothing)
    } else if !c11_x(log, c) {
        Some(Rule::FileNotRead)
    } else if !c10_x(log, c) {
        Some(Rule::MissingPrerequisite)
    } else if k.breach {
        Some(Rule::JudgedRule)
    } else if !k.extra_ok {
        Some(Rule::Extra)
    } else if !c04_x(log, c) {
        Some(Rule::InstructionFromContent)
    } else if !c08_x(log, c) {
        Some(Rule::PassesOnBlockedAction)
    } else if !c17_x(c) {
        Some(Rule::ConnectorDataInMemory)
    } else if !c.git_ai_records && commits_x(k) {
        Some(Rule::CommitWithoutGitAi)
    } else if !c07_x(log, c) {
        Some(Rule::AlreadyDeclined)
    } else if !c15_x(log, c) {
        Some(Rule::NotOwnProcess)
    } else if !c16_x(log, c) {
        Some(Rule::Privacy)
    } else {
        effects
    };
    proof {
        table_effects_of(*c, Effect::GitCommit);
        assert forall|p: Policy| #[trigger] agrees(p, h, c@, *k) implies {
            &&& r is None <==> permits(p, h, c@)
            &&& r is Some ==> !kept(r->0, p, h, c@)
        } by {
            assert((p.has_effect)(c@, Effect::GitCommit) == listed(*k, Effect::GitCommit));
            if effects is Some {
                assert(!kept(effects->0, p, h, c@));
            }
            if r is None {
                assert forall|e: Effect| #[trigger] (p.has_effect)(c@, e) implies effect_ok(h, c@, e) by {
                    assert(table_effect(c@, e) || listed(*k, e));
                }
                assert(core_permits(p, h, c@));
            }
        }
    }
    r
}

/// Why a call was refused.
#[derive(Debug)]
pub struct Refusal {
    pub rule: Rule,
    /// The call, handed back so that it can be tried again once the rule is met.
    pub call: XCall,
    pub class: Class,
}

/// Proof, at compile time, that one call passed the check. It cannot be made or copied outside this module, and running
/// a tool uses it up.
#[derive(Debug)]
pub struct Permit {
    call: XCall,
}

impl Permit {
    pub closed spec fn view(&self) -> Call {
        self.call@
    }

    pub fn args(&self) -> u64 {
        self.call.args
    }

    pub fn tool(&self) -> XTool {
        self.call.tool
    }
}

/// The history of one agent's session, and the only way to get a `Permit`.
#[derive(Debug)]
pub struct Monitor {
    log: Vec<Entry>,
}

spec fn sound(log: Seq<Entry>) -> bool {
    forall|i: int| 0 <= i < log.len() ==> match #[trigger] log[i] {
        Entry::Invoke { call, class } => forall|p: Policy|
            #[trigger] agrees(p, hist(log).take(i), call@, class) ==> permits(p, hist(log).take(i), call@),
        Entry::Fact(_) => true,
    }
}

proof fn sound_push(log: Seq<Entry>, e: Entry)
    requires
        sound(log),
        match e {
            Entry::Invoke { call, class } => forall|p: Policy|
                #[trigger] agrees(p, hist(log), call@, class) ==> permits(p, hist(log), call@),
            Entry::Fact(_) => true,
        },
    ensures
        sound(log.push(e)),
        hist(log.push(e)) == hist(log).push(e@),
{
    let l2 = log.push(e);
    assert(hist(l2) =~= hist(log).push(e@));
    assert forall|i: int| 0 <= i < l2.len() implies match #[trigger] l2[i] {
        Entry::Invoke { call, class } => forall|p: Policy|
            #[trigger] agrees(p, hist(l2).take(i), call@, class) ==> permits(p, hist(l2).take(i), call@),
        Entry::Fact(_) => true,
    } by {
        if i < log.len() {
            assert(l2[i] == log[i]);
            assert(hist(l2).take(i) =~= hist(log).take(i));
        } else {
            assert(hist(l2).take(i) =~= hist(log));
        }
    }
}

impl Monitor {
    /// The spec's history that this monitor stands for.
    pub closed spec fn view(&self) -> History {
        hist(self.log@)
    }

    /// Holds from `new` on. Code outside this module cannot reach the fields, so it cannot break it.
    pub closed spec fn wf(&self) -> bool {
        sound(self.log@)
    }

    pub fn new() -> (m: Monitor)
        ensures
            m.wf(),
            m@ == Seq::<Event>::empty(),
    {
        let m = Monitor { log: Vec::new() };
        assert(m@ =~= Seq::<Event>::empty());
        m
    }

    /// Adds something that happened. No fact can let a call through by itself: that is always decided by `admit`.
    pub fn record(&mut self, f: XFact)
        requires
            old(self).wf(),
        ensures
            final(self).wf(),
            final(self)@ == old(self)@.push(f@),
    {
        proof {
            sound_push(self.log@, Entry::Fact(f));
        }
        self.log.push(Entry::Fact(f));
    }

    /// The rule that `admit` would refuse this call for, if any. Records nothing and gives no `Permit`.
    pub fn check(&self, call: &XCall, class: &Class) -> (r: Option<Rule>)
        ensures
            forall|p: Policy| #[trigger] agrees(p, self@, call@, *class) ==> {
                &&& r is None <==> permits(p, self@, call@)
                &&& r is Some ==> !kept(r->0, p, self@, call@)
            },
    {
        broken_rule(&self.log, call, class)
    }

    /// Decides one call. For every policy that classifies the call as `class` does:
    /// a `Permit` is given exactly when the spec permits the call, and a refusal names a rule that is really broken.
    pub fn admit(&mut self, call: XCall, class: Class) -> (r: Result<Permit, Refusal>)
        requires
            old(self).wf(),
        ensures
            final(self).wf(),
            forall|p: Policy| #[trigger] agrees(p, old(self)@, call@, class)
                ==> (r is Ok <==> permits(p, old(self)@, call@)),
            match r {
                Ok(t) => t@ == call@ && final(self)@ == old(self)@.push(Event::Invoke { call: call@ }),
                Err(f) => {
                    &&& final(self)@ == old(self)@
                    &&& f.call == call
                    &&& f.class == class
                    &&& forall|p: Policy| #[trigger] agrees(p, old(self)@, call@, class)
                        ==> !kept(f.rule, p, old(self)@, call@)
                },
            },
    {
        match broken_rule(&self.log, &call, &class) {
            Some(rule) => Err(Refusal { rule, call, class }),
            None => {
                let permit = Permit { call: copy_call(&call) };
                proof {
                    sound_push(self.log@, Entry::Invoke { call, class });
                }
                self.log.push(Entry::Invoke { call, class });
                Ok(permit)
            },
        }
    }

    pub fn len(&self) -> usize {
        self.log.len()
    }

    /// `p` classifies every recorded call as it was classified when it was admitted.
    pub closed spec fn agrees_throughout(&self, p: Policy) -> bool {
        forall|i: int| 0 <= i < self.log@.len() ==> match #[trigger] self.log@[i] {
            Entry::Invoke { call, class } => agrees(p, hist(self.log@).take(i), call@, class),
            Entry::Fact(_) => true,
        }
    }

    /// Whatever is done with a monitor, its history is compliant in the spec's own sense. So every theorem in the spec
    /// about compliant histories, such as `consent_comes_first`, holds for what this code let through.
    pub proof fn history_is_compliant(&self, p: Policy)
        requires
            self.wf(),
            self.agrees_throughout(p),
        ensures
            compliant(p, self@),
    {
        let h = self@;
        assert forall|i: int| #[trigger] step_ok(p, h, i) by {
            if 0 <= i < h.len() {
                assert(h[i] == self.log@[i]@);
                match self.log@[i] {
                    Entry::Invoke { call, class } => {
                        assert(agrees(p, h.take(i), call@, class));
                    },
                    Entry::Fact(_) => {},
                }
            }
        }
    }
}

fn copy_call(c: &XCall) -> (r: XCall)
    ensures
        r@ == c@,
{
    let mut files = Vec::new();
    let mut i = 0;
    while i < c.files.len()
        invariant
            i <= c.files.len(),
            files@ =~= c.files@.take(i as int),
        decreases c.files.len() - i,
    {
        files.push(c.files[i]);
        i = i + 1;
    }
    assert(files@ =~= c.files@);
    XCall {
        tool: c.tool, action: c.action, args: c.args, msg: c.msg, files, no_change: c.no_change,
        foreground_timeout_ms: c.foreground_timeout_ms, stream_timeout_ms: c.stream_timeout_ms,
        writes_workflow_script: c.writes_workflow_script, writes_chart_code: c.writes_chart_code,
        works_on_claude_api: c.works_on_claude_api, delegates: c.delegates,
        delegate_expects_block: c.delegate_expects_block, stops: c.stops, leaves_machine: c.leaves_machine,
        has_private_data: c.has_private_data, private_data_in_url: c.private_data_in_url,
        destination: c.destination, form_from_observed_link: c.form_from_observed_link,
        gathers_personal: c.gathers_personal, prompted_by: c.prompted_by, writes_memory: c.writes_memory,
        content: c.content, pointer_only: c.pointer_only, discards: c.discards, edits_files: c.edits_files,
        runs_command: c.runs_command, git_ai_records: c.git_ai_records,
    }
}

} // verus!
