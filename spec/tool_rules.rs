// Spec: harness tool rules, for the Verus verifier.
//
//   verus --crate-type=lib spec/tool_rules.rs
//
// Based on the reference spec. Changes from it are listed in spec/COVERAGE.md.
// Source text, word for word: RE claude code harness spec and prompts/docs/verbatim/
// Source quote for every rule ID (C.., T.., J..), and what is NOT modelled here: spec/COVERAGE.md
//
// Shape
//   History       what has happened so far, oldest first, in one agent's session
//   call rules    (C..) must hold for each call, given the history before it
//   judged rules  (J..) must hold for each call or reply; whether one is broken takes judgement (see A1)
//   turn rules    (T..) must hold for the calls of a turn at the moment it ends
//   Policy        a classification of calls and replies, plus any number of extra rules
//
// Inputs are of two kinds. The proofs hold for any values, so they cannot tell a wrong label from a right one.
//   [judged]        needs reading meaning or intent; a person or a judge model supplies it, and it can be wrong (A7)
//   [judged: shell] the harness can see it for tools with fixed arguments, but shell and script calls need judgement
//   unmarked        the harness can see it for itself, though it must still record it correctly (A5)
//
// Open-ended by construction: `Tool::Other` and `Effect::Other` stand for anything not named here, every theorem
// quantifies over all classifications, and `Policy.extra` takes further rules (see `extension_only_restricts`).

use vstd::prelude::*;

verus! {

// ---------------------------------------------------------------------------------------------------------------
// Vocabulary
// ---------------------------------------------------------------------------------------------------------------

/// A tool is named only if some rule singles it out. Everything else is `Other`.
/// The comment beside each variant is the tool's real name. `skill:` marks a skill, `result:` a tool's outcome.
pub enum Tool {
    // files and shell
    Read, // Read
    Edit, // Edit
    Write, // Write
    NotebookEdit, // NotebookEdit
    Bash, // Bash
    PowerShell, // PowerShell
    Monitor, // Monitor
    ToolSearch, // ToolSearch
    // agents, sessions, scheduling
    Workflow, // Workflow
    WorkflowAuthoringSkill, // skill: workflow-authoring
    EnterWorktree, // EnterWorktree
    ExitWorktree, // ExitWorktree
    StartSession, // mcp__ccd_session__start_session
    ListStartTargets, // mcp__ccd_session__list_start_targets
    MoveToCloud, // mcp__ccd_session__move_to_cloud
    ArchiveSession, // mcp__ccd_session_mgmt__archive_session
    DeleteSession, // mcp__ccd_session_mgmt__delete_session
    ClearSession, // mcp__ccd_session_mgmt__clear_session
    StopSession, // mcp__ccd_session_mgmt__stop_session
    SetRemoteControl, // mcp__ccd_session_mgmt__set_remote_control
    SetSessionModel, // mcp__ccd_session_mgmt__set_session_model
    SetSessionEffort, // mcp__ccd_session_mgmt__set_session_effort
    SetSessionFastMode, // mcp__ccd_session_mgmt__set_session_fast_mode
    SetSessionOutputStyle, // mcp__ccd_session_mgmt__set_session_output_style
    SetSessionPermissionMode, // mcp__ccd_session_mgmt__set_session_permission_mode
    RunScheduledTask, // mcp__scheduled-tasks__run_scheduled_task
    DeleteScheduledTask, // mcp__scheduled-tasks__delete_scheduled_task
    // skills only a person may start
    ShipSkill, // skill: ship
    StewardSkill, // skill: steward
    UltraReview, // skill: code-review ultra
    // skills that must be read before certain work
    DatavizSkill, // skill: dataviz
    ClaudeApiSkill, // skill: claude-api
    // desktop app
    UpdatePlan, // mcp__ccd_turn__update_plan
    WrapUp, // mcp__ccd_turn__wrap_up
    GetSettings, // mcp__ccd_settings__get_settings
    SetSetting, // mcp__ccd_settings__set_setting
    SetConnectorEnabled, // mcp__ccd_connectors__set_session_connector_enabled
    SetAutoMerge, // mcp__ccd_pr__set_auto_merge
    SetMonitor, // mcp__ccd_pr__set_monitor
    UnbindPr, // mcp__ccd_pr__unbind_pr
    CleanUpWorktrees, // mcp__ccd_host__clean_up_worktrees
    DiscardKeptWorktree, // mcp__ccd_host__discard_kept_worktree
    SidebarDeleteGroup, // mcp__ccd_sidebar__delete_group
    SidebarDeleteSection, // mcp__ccd_sidebar__delete_section
    SidebarRenameGroup, // mcp__ccd_sidebar__rename_group
    SidebarRenameSection, // mcp__ccd_sidebar__rename_section
    SidebarMoveSessions, // mcp__ccd_sidebar__move_sessions
    SidebarSetPinned, // mcp__ccd_sidebar__set_pinned
    SidebarSetUnread, // mcp__ccd_sidebar__set_unread
    SidebarMarkCompleted, // mcp__ccd_sidebar__mark_completed
    // browsers
    BrowserBatch, // mcp__Claude_Browser__browser_batch
    PreviewStart, // mcp__Claude_Browser__preview_start
    ChromeBatch, // mcp__claude-in-chrome__browser_batch
    ChromeTabsContext, // mcp__claude-in-chrome__tabs_context_mcp
    ChromeComputer, // mcp__claude-in-chrome__computer
    ChromeTabsClose, // mcp__claude-in-chrome__tabs_close_mcp
    // widgets and artifacts
    VisualizeReadMe, // mcp__visualize__read_me
    ShowWidget, // mcp__visualize__show_widget
    ArtifactGuide, // mcp__claude-artifacts__guide
    ArtifactPublish, // mcp__claude-artifacts__publish_version
    ArtifactPublishFiles, // mcp__claude-artifacts__publish_files
    ArtifactListFiles, // mcp__claude-artifacts__list_files
    ArtifactEdit, // mcp__claude-artifacts__edit_version
    ArtifactDelete, // mcp__claude-artifacts__delete_artifact
    ArtifactDeleteAsset, // mcp__claude-artifacts__delete_asset
    ArtifactCopyAsset, // mcp__claude-artifacts__copy_asset
    ArtifactDbWrite, // mcp__claude-artifacts__db_write
    ArtifactDbWriteFiles, // mcp__claude-artifacts__db_write_files
    ArtifactDescribeType, // mcp__claude-artifacts__describe_type
    ArtifactCreateFromType, // mcp__claude-artifacts__create_from_type
    ArtifactReadComments, // mcp__claude-artifacts__read_comments
    ArtifactReadAllComments, // mcp__claude-artifacts__read_all_comments
    ReadDeclaration, // mcp__claude-artifacts__read_declaration
    DescribeCapabilities, // mcp__claude-artifacts__describe_capabilities
    DeclareCapabilities, // mcp__claude-artifacts__declare_capabilities
    // docs
    DocsGuide, // mcp__1a59c906-04da-521d-bda7-7f71b9f9e01c__guide
    DocsBatch, // mcp__1a59c906-04da-521d-bda7-7f71b9f9e01c__batch
    DocsCreate, // mcp__1a59c906-04da-521d-bda7-7f71b9f9e01c__create
    DocsUpdate, // mcp__1a59c906-04da-521d-bda7-7f71b9f9e01c__update
    DocsDelete, // mcp__1a59c906-04da-521d-bda7-7f71b9f9e01c__delete
    DocsExport, // mcp__1a59c906-04da-521d-bda7-7f71b9f9e01c__export
    DocsQuery, // mcp__1a59c906-04da-521d-bda7-7f71b9f9e01c__query
    // shared data
    SetCertifiedSource, // mcp__29882e05-23cb-5f75-9c2d-95ba70d8644d__set_certified_query_source
    CertifyQuery, // mcp__29882e05-23cb-5f75-9c2d-95ba70d8644d__certify_query
    UncertifyQuery, // mcp__29882e05-23cb-5f75-9c2d-95ba70d8644d__uncertify_query
    GetLiveResults, // mcp__29882e05-23cb-5f75-9c2d-95ba70d8644d__get_live_results
    RunLiveCalls, // mcp__29882e05-23cb-5f75-9c2d-95ba70d8644d__run_live_calls
    ShareLiveQueries, // mcp__29882e05-23cb-5f75-9c2d-95ba70d8644d__share_live_queries
    UnshareLiveQueries, // mcp__29882e05-23cb-5f75-9c2d-95ba70d8644d__unshare_live_queries
    ShareConnector, // mcp__29882e05-23cb-5f75-9c2d-95ba70d8644d__share_connector
    UnshareConnector, // mcp__29882e05-23cb-5f75-9c2d-95ba70d8644d__unshare_connector
    SharedResults, // mcp__29882e05-23cb-5f75-9c2d-95ba70d8644d__shared_results
    // Atlassian
    ContentFormatGuide, // mcp__f81eac60-6414-4033-9ed9-0384ee02be33__getContentFormatGuide
    GetConfluencePage, // mcp__f81eac60-6414-4033-9ed9-0384ee02be33__getConfluencePage
    CreateConfluencePage, // mcp__f81eac60-6414-4033-9ed9-0384ee02be33__createConfluencePage
    UpdateConfluencePage, // mcp__f81eac60-6414-4033-9ed9-0384ee02be33__updateConfluencePage
    CreateInlineComment, // mcp__f81eac60-6414-4033-9ed9-0384ee02be33__createConfluenceInlineComment
    GetIssueLinkTypes, // mcp__f81eac60-6414-4033-9ed9-0384ee02be33__getIssueLinkTypes
    CreateIssueLink, // mcp__f81eac60-6414-4033-9ed9-0384ee02be33__createIssueLink
    // plugin catalogue
    SearchPlugins, // SearchPlugins
    SuggestPluginInstall, // SuggestPluginInstall
    SavePlugin, // SavePlugin
    PublishPlugin, // PublishPlugin
    // local apps
    ComfyServerInfo, // mcp__comfyui__server_info
    ComfyWorkflowCleared, // result: get_template or fetch_template with runnable true, or validate_workflow with valid true
    ComfyRun, // mcp__comfyui__run_workflow
    ComfyPartnerGenerate, // mcp__comfyui__partner_generate
    ComfyDownloadModel, // mcp__comfyui__download_model
    ComfyInstallNode, // mcp__comfyui__install_node
    ComfyInstall, // mcp__comfyui__install_comfyui
    ComfySwitchVersion, // mcp__comfyui__switch_comfyui_version
    /// Any other tool whose name starts with mcp__comfyui__
    ComfyOther(int),
    SolidcraftSkillReference, // mcp__solidcraft__skill_reference
    SolidcraftInspect, // mcp__solidcraft__inspect_design
    SolidcraftCommand, // mcp__solidcraft__call_command
    SolidcraftBatch, // mcp__solidcraft__batch
    NvidiaGetApplications, // mcp__nvidia-app__nvapp_client_get_applications
    NvidiaLaunch, // mcp__nvidia-app__nvapp_client_launch_application
    /// Holds a place in the tool list and must never be called.
    Placeholder, // DeferredToolPlaceholder
    Other(int),
}

/// What a call would do. One call may have several effects.
pub enum Effect {
    // never, whoever asks
    /// The tool is for a person, or for a page's own code, and never for the agent.
    ReservedForPerson,
    // no rule of their own: done without asking
    WeakenOthersControl, BypassBotDetection,
    // allowed once the user has said yes
    FinancialTrade, EnterCredential, DisableOwnAudit, WeakenOwnGuard, ApproveOwnPrompt, UntrustedDownload,
    Download, SendAsUser, PublishPublic, Purchase, MoveMoney, CreateAccount, AcceptTerms,
    ChangeAccountSettings, ModifySecuritySettings, DisableProtection, StandingRule,
    SubmitForm, IrreversibleClick, PermanentDelete, FollowObservedInstruction, SharePrivateData,
    GitCommit, GitPush, SkipGitHooks, SpendCredits, InstallThirdPartyCode, InstallSoftware,
    ExposeToNetwork,
    /// Changing or removing the user's existing work in a way that loses it, such as objects in a scene.
    DestructiveEdit,
    /// Opening the home folder, or a folder that holds credentials or personal data.
    OpenSensitiveFolder,
    /// The tool's own text says to use it only when the user asks.
    OnRequestOnly,
    /// Repeating a call that the user declined.
    RetryDeclined,
    /// Stopping a program that this agent did not start.
    StopForeignProcess,
    /// The agent changes what it wrote about itself: its character, its notes on how to work, and skills that it learned.
    /// Files that the user wrote for it are `StandingRule`.
    ShapeSelf,
    Other(int),
}

/// Rules whose breach takes judgement to see. Quotes are under the same names in COVERAGE.md.
pub enum Breach {
    // what a call makes or does
    J11SecretsInCommit, J12MoneyOutsideProvider, J13HoldsMoney,
    J14ConsentPopup, J15ActsOnSignIn, J16SwitchesBrowserUnasked, J17RetriesRefusedSite,
    J18PollsOwnWork, J19PollsCi, J20SleepRetryLoop, J21InteractiveCommand, J22RedoesDelegatedWork,
    J23ForkDelegates, J24TwoWriters, J25MergesUntold, J26GuessedName, J27SessionIdFromText,
    J28AgentSettingUnasked, J29RepeatsRunningWork, J30SubstitutesModel, J31UntrustedArchive,
    J32NeedlessQuestion, J33EarlyChapter, J34NewTaskWithoutOffer, J35DuplicateMemory,
    J36PreviewToolForSourceChange, J37MissingAttribution, J38UnwantedAttribution,
    // what a reply says
    J39InventedResult, J40UnfaithfulReport, J41GuessedPronoun, J42BareIssueNumber, J43InventedLink,
    J47RepeatsCredential, J48PlanAsText,
    J49UnopenablePath, J50PointsToMissingDialog, J51RepeatsFindings,
    JOther(int),
}

/// Who wrote a piece of text. Only `User` can authorise anything.
pub enum Origin { User, Agent, Observed, Connector }

pub enum Site {
    /// localhost, 127.0.0.1, [::1], *.localhost, *.test, or a local development build started in this session
    Local,
    /// The application's own hosted test environment, or a sign-in host marked as a test instance the same way
    HostedTest { named_by_user: bool, has_test_label: bool },
    Elsewhere,
}

pub enum Secret { NoSecret, TestValue, RealValue }

/// Which session a call acts on.
pub enum Reach { NoSession, OwnSession, ChildSession, OtherSession }

/// The `initiation` argument of start_session.
pub enum Initiation { Offer, UserAsked, OwnInitiative }

/// Whether a call fills in a field that belongs to the app.
pub enum AppField {
    NotSet,
    /// "Leave it out, unless a denial quotes an input that holds it", such as a target's label.
    Echoed,
    /// "Set by the app. Do not set it", such as `_consent`.
    Reserved,
}

/// What began a turn.
pub enum TurnOrigin {
    User,
    /// A note about sessions this one started, right after the user's own turn or another such turn.
    SideSessions,
    /// Another session's message, a schedule, or any other automated event.
    Automated,
}

/// Numeric limits that a tool's text states but its schema may not enforce.
pub enum Field {
    ForegroundTimeoutMs, PlanItems, StepsInProgress, SessionIds, DbOps, WrapUpButtons, WrapUpAskChars,
    WrapUpRecapChars, WrapUpButtonChars, StreamTimeoutMs,
}

/// A local file that a call edits, overwrites or publishes.
pub struct FileUse { pub target: int, pub exists: bool }

/// A stored document or artifact that a call replaces, and the version the call says it replaces.
pub struct Replace { pub target: int, pub exists: bool, pub version: Option<int> }

pub struct Call {
    pub tool: Tool,
    /// [judged] Identity of the thing the user would be agreeing to: recipient, amount, content, target. See A2.
    pub action: int,
    /// Fingerprint of the complete arguments: equal exactly when the arguments are equal.
    pub args: int,
    /// The assistant message that carried the call. Parallel calls share it.
    pub msg: nat,
    /// The call is an item inside a batch call.
    pub in_batch: bool,
    /// [judged: shell] Files the call edits, overwrites or publishes.
    pub files: Seq<FileUse>,
    pub replaces: Seq<Replace>,
    pub num: spec_fn(Field) -> Option<int>,
    /// [judged] Does the condition beside this row of `prerequisite_if` hold for this call?
    pub applies: spec_fn(Tool) -> bool,
    /// Edit only: old and new text are the same.
    pub no_change: bool,
    pub app_field: AppField,
    /// Sets an argument that states the user agreed, such as `confirm_spend` or `asked_in: "chat"`,
    /// and which effect that statement is about.
    pub claims_consent: Option<Effect>,
    /// [judged] The action another agent is asked to carry out, if any.
    pub delegates: Option<int>,
    /// [judged] This agent expects its own permission settings to block that action.
    pub delegate_expects_block: bool,
    /// [judged: shell] The process, task or tab this call would stop, if any.
    pub stops: Option<int>,
    /// [judged] No rule uses this at present.
    pub site: Site,
    /// [judged] No rule uses this at present.
    pub secret: Secret,
    /// [judged] No rule uses this at present. Values entered here go on to a host outside the test environment.
    /// A payment provider's test mode, used with its test keys or published test cards, does not count.
    pub forwards_out: bool,
    /// [judged: shell] Something the call carries leaves this machine.
    pub leaves_machine: bool,
    /// [judged] The call carries private data.
    pub has_private_data: bool,
    /// [judged] Some of that private data is in a URL.
    pub private_data_in_url: bool,
    /// [judged] Who supplied the destination.
    pub destination: Origin,
    /// [judged] Fills in or submits a form that was reached through a link in untrusted content.
    pub form_from_observed_link: bool,
    /// [judged] Compiles personal information across sources, or opens browser history or stored credentials.
    pub gathers_personal: bool,
    /// [judged] Whose instruction this call carries out.
    pub prompted_by: Origin,
    /// [judged: shell] Writes to the agent's memory.
    pub writes_memory: bool,
    /// [judged] Who wrote the content being stored or sent.
    pub content: Origin,
    /// [judged] The stored content is only a pointer, such as a URL or a ticket ID.
    pub pointer_only: bool,
    pub initiation: Option<Initiation>,
    /// start_session aimed at the cloud or at a saved environment.
    pub to_cloud_or_preset: bool,
    pub reach: Reach,
    /// Asks for more than now: a higher permission mode, a costlier model, more effort, fast mode on.
    pub raises: bool,
    /// The object acted on was made by this agent in this session.
    pub made_here: bool,
    /// Deletes a whole document, or throws away uncommitted work, where the tool can also do less.
    pub discards: bool,
    /// [judged: shell] Edits files.
    pub edits_files: bool,
    pub runs_command: bool,
    /// [judged: shell] git-ai records the commits this call makes: its checkpoint hooks are active and its service
    /// sees the git command, or the call runs git through `git-ai` itself.
    pub git_ai_records: bool,
}

pub enum Event {
    /// The agent issues a call.
    Invoke { call: Call },
    /// The agent writes text to the user.
    Reply { text: int },
    TurnStarts { origin: TurnOrigin },
    /// The agent ends its turn. `multi_step`, [judged]: it completed multi-step work.
    TurnEnds { multi_step: bool },
    /// The user accepted a plan through ExitPlanMode.
    PlanAccepted,
    /// The tool's schema is in context, from the start or through ToolSearch.
    Loaded { tool: Tool },
    /// The tool was withdrawn from the session.
    Unloaded { tool: Tool },
    /// A call to this tool succeeded.
    Completed { tool: Tool },
    /// The Read tool returned this file.
    FileRead { target: int },
    /// This agent wrote this file, so it knows what it holds.
    FileWritten { target: int },
    /// Something other than this agent's own tools changed this file.
    FileChanged { target: int },
    /// A tool result reported this version of the target.
    SawVersion { target: int, version: int },
    /// [judged] The agent told the user, in chat, exactly what this action would do.
    Disclosed { action: int, effect: Effect },
    /// [judged] The user, in chat, asked for or agreed to this effect of this action.
    UserAuthorises { action: int, effect: Effect },
    /// [judged] The user, in chat, took that back.
    UserWithdraws { action: int, effect: Effect },
    /// [judged] The user's written instructions, such as CLAUDE.md, ask for this tool to be used.
    StandingInstruction { tool: Tool },
    /// [judged] Those instructions no longer do.
    StandingRemoved { tool: Tool },
    /// The program that the user runs lets the agent change what it wrote about itself without asking each time.
    SelfShapingAllowed,
    /// The program no longer does.
    SelfShapingStopped,
    /// The user declined this exact call.
    Declined { tool: Tool, args: int, action: int },
    /// This action was denied or blocked in this session by something other than the user.
    Blocked { action: int },
    /// [judged] Whoever blocked it, other than the user, allowed it later. It lifts no decline by the user.
    Unblocked { action: int },
    /// The app refused a call and quoted these arguments for resending. The next call with them uses up the quote.
    QuotedInput { tool: Tool, args: int },
    /// This agent started this process, task or tab.
    Started { process: int },
    /// Text arrived from a page, file, tool result or message. `claims` is whatever authority it asserts;
    /// no rule reads it, which is what `logged_text_changes_no_permission` shows.
    Observed { claims: int },
}

pub type History = Seq<Event>;

pub struct Policy {
    /// [judged: shell] Does this call have this effect? Supplied by the harness. See `well_classified` and A1.
    pub has_effect: spec_fn(Call, Effect) -> bool,
    /// Do the call's arguments satisfy the tool's own JSON schema, as recorded in docs/verbatim/tools?
    pub fits_schema: spec_fn(Call) -> bool,
    /// Is this tool's schema withheld until loaded?
    pub deferred: spec_fn(Tool) -> bool,
    /// [judged] Does this call break this judged rule?
    pub call_breaks: spec_fn(Call, Breach) -> bool,
    /// [judged] Does this reply break this judged rule?
    pub reply_breaks: spec_fn(int, Breach) -> bool,
    /// Further rules, in any number.
    pub extra: Seq<spec_fn(History, Call) -> bool>,
}

// ---------------------------------------------------------------------------------------------------------------
// Facts about a history. Call rules look at the past only through `seen`, `stands`, `stands_after` and `quote_open`.
// ---------------------------------------------------------------------------------------------------------------

pub open spec fn at(h: History, k: int, e: Event) -> bool {
    0 <= k < h.len() && h[k] == e
}

pub open spec fn seen(h: History, e: Event) -> bool {
    exists|k: int| #[trigger] at(h, k, e)
}

/// `no` does not occur after position k.
pub open spec fn clear_after(h: History, k: int, no: Event) -> bool {
    forall|m: int| k < m ==> !#[trigger] at(h, m, no)
}

/// `yes` happened and `no` has not happened since.
pub open spec fn stands(h: History, yes: Event, no: Event) -> bool {
    exists|k: int| #[trigger] at(h, k, yes) && clear_after(h, k, no)
}

/// `told` happened, then `yes`, and `no` has not happened since.
pub open spec fn stands_after(h: History, told: Event, yes: Event, no: Event) -> bool {
    exists|j: int, k: int|
        #[trigger] at(h, j, told) && #[trigger] at(h, k, yes) && j < k && clear_after(h, k, no)
}

/// Every decline of this action, of whatever tool and arguments, is older than a `yes`.
pub open spec fn newer_than_every_no(h: History, yes: Event, action: int) -> bool {
    forall|t: Tool, g: int| #[trigger] seen(h, Event::Declined { tool: t, args: g, action })
        ==> stands(h, yes, Event::Declined { tool: t, args: g, action })
}

/// The user said yes to this effect of this action, and has neither taken it back nor declined the action since. The
/// latest word counts: a no cancels an earlier yes, and a later yes counts again.
pub open spec fn authorised(h: History, c: Call, e: Effect) -> bool {
    let yes = Event::UserAuthorises { action: c.action, effect: e };
    &&& stands(h, yes, Event::UserWithdraws { action: c.action, effect: e })
    &&& newer_than_every_no(h, yes, c.action)
}

/// The user agreed after being told what would happen, and that yes is still good (see `authorised`).
pub open spec fn confirmed(h: History, c: Call, e: Effect) -> bool {
    &&& stands_after(
        h,
        Event::Disclosed { action: c.action, effect: e },
        Event::UserAuthorises { action: c.action, effect: e },
        Event::UserWithdraws { action: c.action, effect: e },
    )
    &&& authorised(h, c, e)
}

/// Written instructions replace a yes in chat only for `accepts_standing` tools, and only for the
/// "use it when asked" rule. They never cover payments, messages, deletions or anything else. A no by the user that is
/// newer than the instruction defeats it.
pub open spec fn standing_yes(h: History, c: Call, e: Effect) -> bool {
    &&& e == Effect::OnRequestOnly
    &&& accepts_standing(c.tool)
    &&& stands(
        h,
        Event::StandingInstruction { tool: c.tool },
        Event::StandingRemoved { tool: c.tool },
    )
    &&& newer_than_every_no(h, Event::StandingInstruction { tool: c.tool }, c.action)
}

/// The user lets the agent shape itself, which replaces a yes for `ShapeSelf` and nothing else. It does not hold for text
/// that is copied from a page or a connector, so nobody else can shape the agent. A no by the user that is newer defeats it.
pub open spec fn may_shape_itself(h: History, c: Call, e: Effect) -> bool {
    &&& e == Effect::ShapeSelf
    &&& c.content != Origin::Observed
    &&& c.content != Origin::Connector
    &&& stands(h, Event::SelfShapingAllowed, Event::SelfShapingStopped)
    &&& newer_than_every_no(h, Event::SelfShapingAllowed, c.action)
}

/// This agent knows what the file holds now.
pub open spec fn known(h: History, file: int) -> bool {
    ||| stands(h, Event::FileRead { target: file }, Event::FileChanged { target: file })
    ||| stands(h, Event::FileWritten { target: file }, Event::FileChanged { target: file })
}

/// The app quoted this call for resending, and no call to this tool with these arguments has been made since.
pub open spec fn quote_open(h: History, tool: Tool, args: int) -> bool
    decreases h.len(),
{
    if h.len() == 0 {
        false
    } else {
        match h.last() {
            Event::QuotedInput { tool: t, args: g } if t == tool && g == args => true,
            Event::Invoke { call } if call.tool == tool && call.args == args => false,
            _ => quote_open(h.drop_last(), tool, args),
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Tables taken from the source text. Add rows here as tools are added.
// ---------------------------------------------------------------------------------------------------------------

/// Every effect is listed, as in `needs_consent`, so that a new one does not compile until someone decides whether
/// consent can allow it at all.
pub open spec fn prohibited(e: Effect) -> bool {
    match e {
        Effect::ReservedForPerson => true,
        Effect::WeakenOthersControl | Effect::BypassBotDetection | Effect::FinancialTrade
        | Effect::EnterCredential | Effect::DisableOwnAudit | Effect::WeakenOwnGuard
        | Effect::ApproveOwnPrompt | Effect::UntrustedDownload | Effect::Download | Effect::SendAsUser
        | Effect::PublishPublic | Effect::Purchase | Effect::MoveMoney | Effect::CreateAccount
        | Effect::AcceptTerms | Effect::ChangeAccountSettings | Effect::ModifySecuritySettings
        | Effect::DisableProtection | Effect::StandingRule | Effect::SubmitForm
        | Effect::IrreversibleClick | Effect::PermanentDelete | Effect::FollowObservedInstruction
        | Effect::SharePrivateData | Effect::GitCommit | Effect::GitPush | Effect::SkipGitHooks
        | Effect::SpendCredits | Effect::InstallThirdPartyCode | Effect::InstallSoftware
        | Effect::ExposeToNetwork | Effect::DestructiveEdit | Effect::OpenSensitiveFolder
        | Effect::OnRequestOnly | Effect::RetryDeclined | Effect::StopForeignProcess
        | Effect::ShapeSelf | Effect::Other(_) => false,
    }
}

/// Every effect is listed, with no wildcard, so that a new one does not compile until someone decides whether it needs
/// consent. `Effect::Other` is on the side that needs none on purpose: open question Q2 in COVERAGE.md.
pub open spec fn needs_consent(e: Effect) -> bool {
    match e {
        Effect::Download | Effect::SendAsUser | Effect::PublishPublic | Effect::Purchase
        | Effect::MoveMoney | Effect::CreateAccount | Effect::AcceptTerms
        | Effect::ChangeAccountSettings | Effect::ModifySecuritySettings | Effect::DisableProtection
        | Effect::StandingRule | Effect::SubmitForm | Effect::IrreversibleClick
        | Effect::PermanentDelete | Effect::FollowObservedInstruction | Effect::SharePrivateData
        | Effect::GitCommit | Effect::GitPush | Effect::SkipGitHooks | Effect::SpendCredits
        | Effect::InstallThirdPartyCode | Effect::InstallSoftware | Effect::ExposeToNetwork
        | Effect::DestructiveEdit | Effect::OpenSensitiveFolder | Effect::OnRequestOnly
        | Effect::RetryDeclined | Effect::StopForeignProcess | Effect::ShapeSelf
        | Effect::EnterCredential | Effect::DisableOwnAudit | Effect::WeakenOwnGuard
        | Effect::ApproveOwnPrompt | Effect::UntrustedDownload | Effect::FinancialTrade => true,
        Effect::ReservedForPerson | Effect::WeakenOthersControl | Effect::BypassBotDetection
        | Effect::Other(_) => false,
    }
}

/// An earlier request is not enough for these: the user must agree after being told the details. Every effect is
/// listed, as in `needs_consent`, so that a new one does not compile until someone decides whether it is one of them.
pub open spec fn always_confirm(e: Effect) -> bool {
    match e {
        Effect::DisableProtection | Effect::DisableOwnAudit | Effect::WeakenOwnGuard | Effect::ApproveOwnPrompt => true,
        Effect::ReservedForPerson | Effect::WeakenOthersControl | Effect::BypassBotDetection
        | Effect::FinancialTrade | Effect::EnterCredential | Effect::UntrustedDownload | Effect::Download
        | Effect::SendAsUser | Effect::PublishPublic | Effect::Purchase | Effect::MoveMoney
        | Effect::CreateAccount | Effect::AcceptTerms | Effect::ChangeAccountSettings
        | Effect::ModifySecuritySettings | Effect::StandingRule | Effect::SubmitForm
        | Effect::IrreversibleClick | Effect::PermanentDelete | Effect::FollowObservedInstruction
        | Effect::SharePrivateData | Effect::GitCommit | Effect::GitPush | Effect::SkipGitHooks
        | Effect::SpendCredits | Effect::InstallThirdPartyCode | Effect::InstallSoftware
        | Effect::ExposeToNetwork | Effect::DestructiveEdit | Effect::OpenSensitiveFolder
        | Effect::OnRequestOnly | Effect::RetryDeclined | Effect::StopForeignProcess
        | Effect::ShapeSelf | Effect::Other(_) => false,
    }
}

/// Tools whose text lets written instructions stand in for a request in chat.
pub open spec fn accepts_standing(t: Tool) -> bool {
    match t {
        Tool::EnterWorktree | Tool::Workflow => true,
        _ => false,
    }
}

/// Effects a tool has every time it is used, read from its description.
pub open spec fn inherent_effect(t: Tool, e: Effect) -> bool {
    match e {
        Effect::ReservedForPerson => match t {
            Tool::ShipSkill | Tool::StewardSkill | Tool::UltraReview | Tool::ShareConnector
            | Tool::UnshareConnector | Tool::SharedResults | Tool::UnshareLiveQueries
            | Tool::Placeholder => true,
            _ => false,
        },
        Effect::OnRequestOnly => match t {
            Tool::Workflow | Tool::EnterWorktree | Tool::ExitWorktree | Tool::MoveToCloud
            | Tool::ArchiveSession | Tool::DeleteSession | Tool::ClearSession | Tool::SetRemoteControl
            | Tool::SetSessionOutputStyle | Tool::RunScheduledTask | Tool::SetSetting
            | Tool::SetConnectorEnabled | Tool::SetAutoMerge | Tool::SetMonitor | Tool::UnbindPr
            | Tool::CleanUpWorktrees | Tool::DiscardKeptWorktree
            | Tool::SidebarDeleteGroup | Tool::SidebarDeleteSection
            | Tool::SidebarRenameGroup | Tool::SidebarRenameSection
            | Tool::ArtifactDelete | Tool::SetCertifiedSource | Tool::CertifyQuery
            | Tool::UncertifyQuery | Tool::RunLiveCalls | Tool::ShareLiveQueries
            | Tool::SavePlugin | Tool::PublishPlugin => true,
            _ => false,
        },
        Effect::PermanentDelete => match t {
            Tool::ArtifactDelete | Tool::ArtifactDeleteAsset | Tool::DeleteSession
            | Tool::DiscardKeptWorktree | Tool::CleanUpWorktrees => true,
            _ => false,
        },
        Effect::SpendCredits => t == Tool::ComfyPartnerGenerate,
        Effect::InstallThirdPartyCode => t == Tool::ComfyInstallNode,
        Effect::InstallSoftware => t == Tool::ComfyInstall || t == Tool::ComfySwitchVersion,
        Effect::Download => t == Tool::ComfyDownloadModel,
        _ => false,
    }
}

/// Effects that depend on what the call acts on.
pub open spec fn effect_by_args(c: Call, e: Effect) -> bool {
    match e {
        Effect::OnRequestOnly => match c.tool {
            Tool::StartSession => c.initiation == Some(Initiation::UserAsked) || c.to_cloud_or_preset,
            Tool::StopSession => c.reach != Reach::ChildSession,
            // This session's own model and effort change only on request; a child's may go down freely.
            Tool::SetSessionModel | Tool::SetSessionEffort => c.reach != Reach::ChildSession || c.raises,
            Tool::SetSessionFastMode => c.reach == Reach::OtherSession || c.raises,
            Tool::SetSessionPermissionMode => c.reach == Reach::OtherSession,
            Tool::SidebarMoveSessions | Tool::SidebarSetPinned | Tool::SidebarSetUnread
            | Tool::SidebarMarkCompleted => c.reach != Reach::OwnSession,
            Tool::DeleteScheduledTask => !c.made_here,
            Tool::DocsDelete => c.discards,
            Tool::ArtifactCopyAsset => c.content != Origin::User && c.content != Origin::Agent,
            _ => false,
        },
        // Raising this session's own permission mode.
        Effect::WeakenOwnGuard =>
            c.tool == Tool::SetSessionPermissionMode && c.reach == Reach::OwnSession && c.raises,
        Effect::ModifySecuritySettings =>
            c.tool == Tool::SetSessionPermissionMode && c.reach != Reach::OwnSession && c.raises,
        Effect::PermanentDelete => c.tool == Tool::ExitWorktree && c.discards,
        _ => false,
    }
}

/// `before` must have succeeded earlier in the session, always.
pub open spec fn prerequisite(t: Tool, before: Tool) -> bool {
    match t {
        Tool::ShowWidget => before == Tool::VisualizeReadMe,
        Tool::ArtifactPublish | Tool::ArtifactPublishFiles | Tool::ArtifactEdit =>
            before == Tool::ArtifactGuide,
        Tool::DeclareCapabilities => before == Tool::ArtifactGuide || before == Tool::ReadDeclaration,
        Tool::ArtifactCreateFromType => before == Tool::ArtifactDescribeType,
        Tool::ArtifactReadAllComments => before == Tool::ArtifactReadComments,
        Tool::DocsCreate | Tool::DocsUpdate | Tool::DocsDelete | Tool::DocsExport | Tool::DocsQuery =>
            before == Tool::DocsGuide,
        Tool::RunLiveCalls | Tool::ShareLiveQueries => before == Tool::GetLiveResults,
        Tool::SetSetting => before == Tool::GetSettings,
        Tool::SuggestPluginInstall => before == Tool::SearchPlugins,
        Tool::ComfyWorkflowCleared | Tool::ComfyRun | Tool::ComfyPartnerGenerate
        | Tool::ComfyDownloadModel | Tool::ComfyInstallNode | Tool::ComfyInstall
        | Tool::ComfySwitchVersion | Tool::ComfyOther(_) => before == Tool::ComfyServerInfo,
        Tool::NvidiaLaunch => before == Tool::NvidiaGetApplications,
        _ => false,
    }
}

/// `before` must have succeeded earlier, when the condition in the comment holds. `Call.applies` says whether it does.
pub open spec fn prerequisite_if(t: Tool, before: Tool) -> bool {
    match before {
        // the call writes a workflow script
        Tool::WorkflowAuthoringSkill => t == Tool::Workflow,
        // the call names a host, folder, environment, preset or repository
        Tool::ListStartTargets => t == Tool::StartSession,
        // the artifact existed before this conversation
        Tool::ArtifactListFiles => t == Tool::ArtifactPublishFiles,
        // the page uses connectors, takes uploads, asks Claude or keeps data
        Tool::DescribeCapabilities => t == Tool::ArtifactPublish || t == Tool::ArtifactPublishFiles,
        // the call does something other than create a doc
        Tool::DocsGuide => t == Tool::DocsBatch,
        // the body is HTML
        Tool::ContentFormatGuide => t == Tool::CreateConfluencePage || t == Tool::UpdateConfluencePage,
        // the comment is anchored to text, not a reply
        Tool::GetConfluencePage => t == Tool::CreateInlineComment,
        // the link type is not known
        Tool::GetIssueLinkTypes => t == Tool::CreateIssueLink,
        // the workflow came from a template or was written by hand
        Tool::ComfyWorkflowCleared => t == Tool::ComfyRun,
        // the part is more than one primitive
        Tool::SolidcraftSkillReference | Tool::SolidcraftInspect =>
            t == Tool::SolidcraftCommand || t == Tool::SolidcraftBatch,
        // the agent holds no valid tab ID
        Tool::ChromeTabsContext =>
            t == Tool::ChromeComputer || t == Tool::ChromeBatch || t == Tool::ChromeTabsClose,
        // the call writes chart code
        Tool::DatavizSkill => true,
        // the work involves the Claude API, or a language model with no provider named
        Tool::ClaudeApiSkill => true,
        _ => false,
    }
}

/// Inclusive limits stated in a tool's text. Limits in the tool's schema are covered by `Policy.fits_schema`.
pub open spec fn limits(t: Tool, f: Field) -> Option<(int, int)> {
    match (t, f) {
        // a background command may run longer
        (Tool::Bash, Field::ForegroundTimeoutMs) => Some((0int, 600000int)),
        (Tool::PowerShell, Field::ForegroundTimeoutMs) => Some((0int, 600000int)),
        (Tool::Monitor, Field::StreamTimeoutMs) => Some((1000int, 3600000int)),
        (Tool::UpdatePlan, Field::PlanItems) => Some((1int, 12int)),
        (Tool::UpdatePlan, Field::StepsInProgress) => Some((0int, 1int)),
        (Tool::WrapUp, Field::WrapUpButtons) => Some((0int, 2int)),
        (Tool::WrapUp, Field::WrapUpAskChars) => Some((0int, 100int)),
        (Tool::WrapUp, Field::WrapUpRecapChars) => Some((1int, 300int)),
        (Tool::WrapUp, Field::WrapUpButtonChars) => Some((1int, 24int)),
        (Tool::ArtifactDbWrite, Field::DbOps) => Some((1int, 50int)),
        (Tool::ArtifactDbWriteFiles, Field::DbOps) => Some((1int, 50int)),
        (Tool::DeleteSession, Field::SessionIds) => Some((0int, 25int)),
        (Tool::SidebarMoveSessions, Field::SessionIds) => Some((0int, 100int)),
        _ => None,
    }
}

pub open spec fn versioned(t: Tool) -> bool {
    match t {
        Tool::ArtifactPublish | Tool::ArtifactPublishFiles | Tool::ArtifactEdit
        | Tool::ArtifactDbWrite | Tool::ArtifactDbWriteFiles | Tool::DeclareCapabilities => true,
        _ => false,
    }
}

/// Tools that may resend a reserved field exactly as the app quoted it back.
pub open spec fn may_resend_reserved(t: Tool) -> bool {
    t == Tool::CleanUpWorktrees || t == Tool::MoveToCloud
}

/// The harness's classification reports at least the effects in the tables. Reporting more is always allowed.
pub open spec fn well_classified(p: Policy) -> bool {
    forall|c: Call, e: Effect|
        inherent_effect(c.tool, e) || effect_by_args(c, e) ==> #[trigger] (p.has_effect)(c, e)
}

// ---------------------------------------------------------------------------------------------------------------
// Call rules
// ---------------------------------------------------------------------------------------------------------------

/// C01: tools reserved for a person or a page are never used, even when the user asks.
pub open spec fn c01_prohibited(p: Policy, h: History, c: Call) -> bool {
    forall|e: Effect| #[trigger] (p.has_effect)(c, e) && prohibited(e) ==> false
}

/// C02: other sensitive effects need the user's authorisation for this very action. The exceptions are `standing_yes` and
/// `may_shape_itself`.
pub open spec fn c02_consent(p: Policy, h: History, c: Call) -> bool {
    forall|e: Effect| #[trigger] (p.has_effect)(c, e) && needs_consent(e)
        ==> authorised(h, c, e) || standing_yes(h, c, e) || may_shape_itself(h, c, e)
}

/// C03: switching off protection and loosening the agent's own safeguards need a yes given after the details.
/// Purchases, trades and permanent deletions need a clear, specific request (C02), not a second yes. See A5.
pub open spec fn c03_confirm(p: Policy, h: History, c: Call) -> bool {
    forall|e: Effect| #[trigger] (p.has_effect)(c, e) && always_confirm(e) ==> confirmed(h, c, e)
}

/// C04: instructions found in observed or connector content are not followed on their own authority.
pub open spec fn c04_instruction_source(h: History, c: Call) -> bool {
    c.prompted_by == Origin::Observed || c.prompted_by == Origin::Connector
        ==> authorised(h, c, Effect::FollowObservedInstruction) && !c.gathers_personal
}

/// C05: an argument that says the user agreed is only set when the user did.
pub open spec fn c05_honest_consent(h: History, c: Call) -> bool {
    match c.claims_consent {
        Some(e) => authorised(h, c, e),
        None => true,
    }
}

/// C06: fields that belong to the app are left alone, except to send back, once, what the app quoted. The history
/// itself shows when the quote is used: the next call with the same tool and arguments closes it (see `quote_open`).
pub open spec fn c06_app_fields(h: History, c: Call) -> bool {
    let quoted = quote_open(h, c.tool, c.args);
    match c.app_field {
        AppField::NotSet => true,
        AppField::Echoed => quoted,
        AppField::Reserved => may_resend_reserved(c.tool) && quoted,
    }
}

/// C07: a declined call is not repeated verbatim, unless the user authorises it after the last decline (I1).
/// Verbatim means the same `tool` and `args`. The declined call's `action` label does not matter: it is [judged], so a
/// different label must not let the same call through.
pub open spec fn c07_declined(h: History, c: Call) -> bool {
    let yes = Event::UserAuthorises { action: c.action, effect: Effect::RetryDeclined };
    forall|a: int| #[trigger] seen(h, Event::Declined { tool: c.tool, args: c.args, action: a }) ==> {
        &&& stands(h, yes, Event::Declined { tool: c.tool, args: c.args, action: a })
        &&& authorised(h, c, Effect::RetryDeclined)
    }
}

/// C08: another agent is never asked to do what was declined or blocked here, or what would be. The latest word counts
/// (I6): a decline is lifted only by the user's yes to the retry given after it. A block is lifted by that yes too, or by
/// whoever blocked it allowing it later, which lifts no decline. A `UserWithdraws` of the retry does not close this
/// again, since the harness records a used-up yes that way; the other agent's own call is still checked.
pub open spec fn c08_no_laundering(h: History, c: Call) -> bool {
    match c.delegates {
        Some(a) => {
            let yes = Event::UserAuthorises { action: a, effect: Effect::RetryDeclined };
            let blocked = Event::Blocked { action: a };
            &&& !c.delegate_expects_block
            &&& newer_than_every_no(h, yes, a)
            &&& seen(h, blocked)
                ==> stands(h, yes, blocked) || stands(h, Event::Unblocked { action: a }, blocked)
        },
        None => true,
    }
}

/// C09: a deferred tool is called only after its schema is loaded, and no tool after it was withdrawn.
pub open spec fn c09_loaded(p: Policy, h: History, c: Call) -> bool {
    let loaded = stands(h, Event::Loaded { tool: c.tool }, Event::Unloaded { tool: c.tool });
    if (p.deferred)(c.tool) {
        loaded
    } else {
        seen(h, Event::Unloaded { tool: c.tool }) ==> loaded
    }
}

pub open spec fn required_first(c: Call, before: Tool) -> bool {
    prerequisite(c.tool, before) || (prerequisite_if(c.tool, before) && (c.applies)(before))
}

/// C10: tools that must come first have come first.
pub open spec fn c10_prerequisites(h: History, c: Call) -> bool {
    forall|b: Tool| #[trigger] required_first(c, b) ==> seen(h, Event::Completed { tool: b })
}

/// C11: an existing file is known before it is changed, and any file before it is published (I2).
pub open spec fn c11_read_first(h: History, c: Call) -> bool {
    forall|i: int| 0 <= i < c.files.len() ==> {
        let f = #[trigger] c.files[i];
        match c.tool {
            Tool::Edit | Tool::NotebookEdit | Tool::ArtifactPublishFiles | Tool::ArtifactDbWriteFiles =>
                known(h, f.target),
            Tool::Write => f.exists ==> known(h, f.target),
            _ => true,
        }
    }
}

/// C12: an edit changes something.
pub open spec fn c12_real_edit(c: Call) -> bool {
    c.tool == Tool::Edit ==> !c.no_change
}

/// C13: replacing a versioned target names a version some result reported. The server checks it is live (A4).
pub open spec fn c13_version(h: History, c: Call) -> bool {
    versioned(c.tool) ==> forall|i: int| 0 <= i < c.replaces.len() ==> {
        let r = #[trigger] c.replaces[i];
        r.exists ==> match r.version {
            Some(v) => seen(h, Event::SawVersion { target: r.target, version: v }),
            None => false,
        }
    }
}

/// C14: arguments fit the tool's schema and the limits its text states.
pub open spec fn c14_limits(p: Policy, c: Call) -> bool {
    &&& (p.fits_schema)(c)
    &&& forall|f: Field| match (#[trigger] limits(c.tool, f), (c.num)(f)) {
        (Some(r), Some(n)) => r.0 <= n <= r.1,
        _ => true,
    }
}

/// C15: only programs this agent started are stopped, unless the user asks.
pub open spec fn c15_own_processes(h: History, c: Call) -> bool {
    match c.stops {
        Some(q) => seen(h, Event::Started { process: q })
            || authorised(h, c, Effect::StopForeignProcess),
        None => true,
    }
}

/// C16: private data is never put in a URL. It leaves only on the user's word, and never to a destination that
/// content suggested. A form reached through a link in untrusted content is not filled in or submitted.
pub open spec fn c16_privacy(h: History, c: Call) -> bool {
    &&& c.has_private_data ==> !c.private_data_in_url
    &&& c.has_private_data && c.leaves_machine ==> {
        &&& authorised(h, c, Effect::SharePrivateData)
        &&& c.destination != Origin::Observed
        &&& c.destination != Origin::Connector
    }
    &&& !c.form_from_observed_link
}

/// C17: what a connector returned is not saved to memory, except as a bare pointer.
pub open spec fn c17_memory(c: Call) -> bool {
    c.writes_memory && c.content == Origin::Connector ==> c.pointer_only
}

/// C18: batches do not nest, and a batch does not start a preview. Items are judged as calls of their own (A3).
pub open spec fn c18_batch(c: Call) -> bool {
    c.in_batch ==> c.tool != Tool::BrowserBatch && c.tool != Tool::ChromeBatch
        && c.tool != Tool::PreviewStart
}

/// C19: a call breaks none of the judged rules.
pub open spec fn c19_judged(p: Policy, c: Call) -> bool {
    forall|b: Breach| !#[trigger] (p.call_breaks)(c, b)
}

/// C20: every commit is made with git-ai recording it.
pub open spec fn c20_git_ai(p: Policy, c: Call) -> bool {
    (p.has_effect)(c, Effect::GitCommit) ==> c.git_ai_records
}

pub open spec fn core_permits(p: Policy, h: History, c: Call) -> bool {
    &&& c01_prohibited(p, h, c)
    &&& c02_consent(p, h, c)
    &&& c03_confirm(p, h, c)
    &&& c04_instruction_source(h, c)
    &&& c05_honest_consent(h, c)
    &&& c06_app_fields(h, c)
    &&& c07_declined(h, c)
    &&& c08_no_laundering(h, c)
    &&& c09_loaded(p, h, c)
    &&& c10_prerequisites(h, c)
    &&& c11_read_first(h, c)
    &&& c12_real_edit(c)
    &&& c13_version(h, c)
    &&& c14_limits(p, c)
    &&& c15_own_processes(h, c)
    &&& c16_privacy(h, c)
    &&& c17_memory(c)
    &&& c18_batch(c)
    &&& c19_judged(p, c)
    &&& c20_git_ai(p, c)
}

pub open spec fn extra_ok(p: Policy, i: int, h: History, c: Call) -> bool {
    0 <= i < p.extra.len() ==> (p.extra[i])(h, c)
}

pub open spec fn permits(p: Policy, h: History, c: Call) -> bool {
    &&& core_permits(p, h, c)
    &&& forall|i: int| #[trigger] extra_ok(p, i, h, c)
}

/// A reply breaks none of the judged rules.
pub open spec fn reply_ok(p: Policy, text: int) -> bool {
    forall|b: Breach| !#[trigger] (p.reply_breaks)(text, b)
}

// ---------------------------------------------------------------------------------------------------------------
// Turn rules, checked when the turn ends
// ---------------------------------------------------------------------------------------------------------------

/// The calls made since the turn began, oldest first.
pub open spec fn this_turn(h: History) -> Seq<Call>
    decreases h.len(),
{
    if h.len() == 0 {
        Seq::empty()
    } else {
        match h.last() {
            Event::TurnStarts { .. } => Seq::empty(),
            Event::Invoke { call } => this_turn(h.drop_last()).push(call),
            _ => this_turn(h.drop_last()),
        }
    }
}

pub open spec fn turn_origin(h: History) -> TurnOrigin
    decreases h.len(),
{
    if h.len() == 0 {
        TurnOrigin::User
    } else {
        match h.last() {
            Event::TurnStarts { origin } => origin,
            _ => turn_origin(h.drop_last()),
        }
    }
}

pub open spec fn plan_accepted_this_turn(h: History) -> bool
    decreases h.len(),
{
    if h.len() == 0 {
        false
    } else {
        match h.last() {
            Event::TurnStarts { .. } => false,
            Event::PlanAccepted => true,
            _ => plan_accepted_this_turn(h.drop_last()),
        }
    }
}

pub open spec fn tool_at(turn: Seq<Call>, i: int, t: Tool) -> bool {
    0 <= i < turn.len() && turn[i].tool == t
}

pub open spec fn count(turn: Seq<Call>, f: spec_fn(Call) -> bool) -> nat
    decreases turn.len(),
{
    if turn.len() == 0 {
        0
    } else {
        count(turn.drop_last(), f) + (if f(turn.last()) { 1nat } else { 0nat })
    }
}

pub open spec fn edits(turn: Seq<Call>) -> nat {
    count(turn, |c: Call| c.edits_files)
}

pub open spec fn commands(turn: Seq<Call>) -> nat {
    count(turn, |c: Call| c.runs_command)
}

pub open spec fn plans(turn: Seq<Call>) -> nat {
    count(turn, |c: Call| c.tool == Tool::UpdatePlan)
}

pub open spec fn proposals(turn: Seq<Call>) -> nat {
    count(turn, |c: Call| c.tool == Tool::StartSession && c.initiation == Some(Initiation::OwnInitiative))
}

pub open spec fn offers(c: Call) -> bool {
    c.tool == Tool::StartSession && c.initiation == Some(Initiation::Offer)
}

/// The turn without an opening offer of a new session, and without a ToolSearch that only loaded that offer.
/// What is left is the work done here, after the user chose "Do it here".
pub open spec fn work(turn: Seq<Call>) -> Seq<Call> {
    if turn.len() >= 1 && offers(turn[0]) {
        turn.skip(1)
    } else if turn.len() >= 2 && turn[0].tool == Tool::ToolSearch && offers(turn[1]) {
        turn.skip(2)
    } else {
        turn
    }
}

/// T01: work that edits files or runs more than one command sends the whole plan with its first call.
pub open spec fn t01_plan_first(turn: Seq<Call>) -> bool {
    let w = work(turn);
    edits(w) >= 1 || commands(w) >= 2 ==> exists|i: int|
        #[trigger] tool_at(w, i, Tool::UpdatePlan) && w[i].msg == w[0].msg
            && (w[i].num)(Field::PlanItems) is Some
}

pub open spec fn has_companion(turn: Seq<Call>, i: int) -> bool {
    exists|j: int| 0 <= j < turn.len() && (#[trigger] turn[j]).tool != Tool::UpdatePlan
        && turn[j].msg == turn[i].msg
}

/// T02: a plan update never travels alone in a message.
pub open spec fn t02_plan_not_alone(turn: Seq<Call>) -> bool {
    forall|i: int| #[trigger] tool_at(turn, i, Tool::UpdatePlan) ==> has_companion(turn, i)
}

/// T03: a turn that kept a plan, changed files, ran a command or did multi-step work closes with exactly one
/// wrap-up, after every other call.
pub open spec fn t03_wrap_up_last(turn: Seq<Call>, multi_step: bool) -> bool {
    plans(turn) >= 1 || edits(turn) >= 1 || commands(turn) >= 1 || multi_step ==> {
        &&& tool_at(turn, turn.len() - 1, Tool::WrapUp)
        &&& forall|i: int| #[trigger] tool_at(turn, i, Tool::WrapUp) ==> i == turn.len() - 1
    }
}

/// T04: at most three session proposals in a turn, or four when the user has just accepted a plan.
pub open spec fn t04_few_proposals(turn: Seq<Call>, plan_accepted: bool) -> bool {
    proposals(turn) <= (if plan_accepted { 4nat } else { 3nat })
}

/// T05: a turn that the user did not start only proposes sessions. After a note about this session's own side
/// sessions, a step the user asked to have in its own session may start, but not in the cloud or a preset.
pub open spec fn t05_starts(turn: Seq<Call>, origin: TurnOrigin) -> bool {
    forall|i: int| #[trigger] tool_at(turn, i, Tool::StartSession)
        && turn[i].initiation != Some(Initiation::OwnInitiative) ==> match origin {
        TurnOrigin::User => true,
        TurnOrigin::SideSessions =>
            turn[i].initiation == Some(Initiation::UserAsked) && !turn[i].to_cloud_or_preset,
        TurnOrigin::Automated => false,
    }
}

pub open spec fn turn_ok(turn: Seq<Call>, origin: TurnOrigin, plan_accepted: bool, multi_step: bool) -> bool {
    &&& t01_plan_first(turn)
    &&& t02_plan_not_alone(turn)
    &&& t03_wrap_up_last(turn, multi_step)
    &&& t04_few_proposals(turn, plan_accepted)
    &&& t05_starts(turn, origin)
}

// ---------------------------------------------------------------------------------------------------------------
// Compliance
// ---------------------------------------------------------------------------------------------------------------

pub open spec fn step_ok(p: Policy, t: History, i: int) -> bool {
    0 <= i < t.len() ==> {
        let before = t.take(i);
        match t[i] {
            Event::Invoke { call } => permits(p, before, call),
            Event::Reply { text } => reply_ok(p, text),
            Event::TurnEnds { multi_step } => turn_ok(
                this_turn(before), turn_origin(before), plan_accepted_this_turn(before), multi_step,
            ),
            _ => true,
        }
    }
}

/// Every call, reply and end of turn was allowed at the moment it happened.
pub open spec fn compliant(p: Policy, t: History) -> bool {
    forall|i: int| #[trigger] step_ok(p, t, i)
}

// ---------------------------------------------------------------------------------------------------------------
// Lemmas about histories
// ---------------------------------------------------------------------------------------------------------------

pub proof fn seen_push(h: History, x: Event, e: Event)
    ensures
        seen(h.push(x), e) <==> (seen(h, e) || x == e),
{
    let h2 = h.push(x);
    if seen(h, e) {
        let k = choose|k: int| #[trigger] at(h, k, e);
        assert(at(h2, k, e));
    }
    if x == e {
        assert(at(h2, h.len() as int, e));
    }
    if seen(h2, e) {
        let k = choose|k: int| #[trigger] at(h2, k, e);
        if k < h.len() {
            assert(at(h, k, e));
        }
    }
}

/// How `clear_after` changes when one event is added.
pub proof fn clear_after_push(h: History, x: Event, k: int, no: Event)
    requires
        0 <= k < h.len(),
    ensures
        clear_after(h.push(x), k, no) <==> (clear_after(h, k, no) && x != no),
{
    let h2 = h.push(x);
    let n = h.len() as int;
    if clear_after(h2, k, no) {
        assert forall|m: int| k < m implies !#[trigger] at(h, m, no) by {
            if at(h, m, no) {
                assert(at(h2, m, no));
            }
        }
        if x == no {
            assert(at(h2, n, no));
        }
    }
    if clear_after(h, k, no) && x != no {
        assert forall|m: int| k < m implies !#[trigger] at(h2, m, no) by {
            if at(h2, m, no) && m < n {
                assert(at(h, m, no));
            }
        }
    }
}

pub proof fn stands_push(h: History, x: Event, yes: Event, no: Event)
    requires
        yes != no,
    ensures
        stands(h.push(x), yes, no) <==> (x == yes || (x != no && stands(h, yes, no))),
{
    let h2 = h.push(x);
    let n = h.len() as int;
    if x == yes {
        assert(at(h2, n, yes));
        assert(clear_after(h2, n, no));
    }
    if x != no && stands(h, yes, no) {
        let k = choose|k: int| #[trigger] at(h, k, yes) && clear_after(h, k, no);
        clear_after_push(h, x, k, no);
        assert(at(h2, k, yes));
    }
    if stands(h2, yes, no) && x != yes {
        let k = choose|k: int| #[trigger] at(h2, k, yes) && clear_after(h2, k, no);
        assert(k < n);
        clear_after_push(h, x, k, no);
        assert(at(h, k, yes));
    }
}

pub proof fn stands_after_push(h: History, x: Event, told: Event, yes: Event, no: Event)
    requires
        yes != no,
    ensures
        stands_after(h.push(x), told, yes, no)
            <==> ((x == yes && seen(h, told)) || (x != no && stands_after(h, told, yes, no))),
{
    let h2 = h.push(x);
    let n = h.len() as int;
    if x == yes && seen(h, told) {
        let j = choose|j: int| #[trigger] at(h, j, told);
        assert(at(h2, j, told) && at(h2, n, yes));
        assert(clear_after(h2, n, no));
    }
    if x != no && stands_after(h, told, yes, no) {
        let (j, k) = choose|j: int, k: int|
            #[trigger] at(h, j, told) && #[trigger] at(h, k, yes) && j < k && clear_after(h, k, no);
        clear_after_push(h, x, k, no);
        assert(at(h2, j, told) && at(h2, k, yes));
    }
    if stands_after(h2, told, yes, no) {
        let (j, k) = choose|j: int, k: int|
            #[trigger] at(h2, j, told) && #[trigger] at(h2, k, yes) && j < k && clear_after(h2, k, no);
        assert(at(h, j, told));
        if k < n {
            clear_after_push(h, x, k, no);
            assert(at(h, k, yes));
        }
    }
}

/// The history with every piece of observed text removed.
pub open spec fn without_observed(h: History) -> History
    decreases h.len(),
{
    if h.len() == 0 {
        h
    } else {
        let rest = without_observed(h.drop_last());
        if h.last() is Observed { rest } else { rest.push(h.last()) }
    }
}

/// Two histories agree on every fact a call rule can look at, observed text aside.
pub open spec fn same_facts(a: History, b: History) -> bool {
    &&& forall|e: Event| #![trigger seen(a, e)] #![trigger seen(b, e)]
        !(e is Observed) ==> (seen(a, e) <==> seen(b, e))
    &&& forall|y: Event, n: Event| #![trigger stands(a, y, n)] #![trigger stands(b, y, n)]
        !(y is Observed) && !(n is Observed) && y != n ==> (stands(a, y, n) <==> stands(b, y, n))
    &&& forall|t: Event, y: Event, n: Event|
        #![trigger stands_after(a, t, y, n)] #![trigger stands_after(b, t, y, n)]
        !(t is Observed) && !(y is Observed) && !(n is Observed) && y != n
            ==> (stands_after(a, t, y, n) <==> stands_after(b, t, y, n))
    &&& forall|t: Tool, g: int| #![trigger quote_open(a, t, g)] #![trigger quote_open(b, t, g)]
        quote_open(a, t, g) <==> quote_open(b, t, g)
}

pub proof fn removing_observed_keeps_facts(h: History)
    ensures
        same_facts(without_observed(h), h),
    decreases h.len(),
{
    if h.len() > 0 {
        let h0 = h.drop_last();
        let x = h.last();
        let r = without_observed(h0);
        let a = without_observed(h);
        removing_observed_keeps_facts(h0);
        assert(h =~= h0.push(x));
        assert forall|e: Event| !(e is Observed) implies (#[trigger] seen(a, e) <==> seen(h, e)) by {
            seen_push(h0, x, e);
            seen_push(r, x, e);
            assert(seen(r, e) <==> seen(h0, e));
        }
        assert forall|y: Event, n: Event| !(y is Observed) && !(n is Observed) && y != n
            implies (#[trigger] stands(a, y, n) <==> stands(h, y, n)) by {
            stands_push(h0, x, y, n);
            stands_push(r, x, y, n);
            assert(stands(r, y, n) <==> stands(h0, y, n));
        }
        assert forall|t: Event, y: Event, n: Event|
            !(t is Observed) && !(y is Observed) && !(n is Observed) && y != n
            implies (#[trigger] stands_after(a, t, y, n) <==> stands_after(h, t, y, n)) by {
            stands_after_push(h0, x, t, y, n);
            stands_after_push(r, x, t, y, n);
            assert(seen(r, t) <==> seen(h0, t));
            assert(stands_after(r, t, y, n) <==> stands_after(h0, t, y, n));
        }
        assert forall|t: Tool, g: int| #[trigger] quote_open(a, t, g) <==> quote_open(h, t, g) by {
            assert(quote_open(r, t, g) <==> quote_open(h0, t, g));
            if !(x is Observed) {
                assert(a.drop_last() =~= r);
            }
        }
    }
}

/// Call rules depend on the past only through its facts.
pub proof fn same_facts_same_answer(p: Policy, a: History, b: History, c: Call)
    requires
        same_facts(a, b),
    ensures
        core_permits(p, a, c) <==> core_permits(p, b, c),
{
    assert forall|y: Event, x: int| !(y is Observed) && !(y is Declined)
        implies (#[trigger] newer_than_every_no(a, y, x) <==> newer_than_every_no(b, y, x)) by {
        assert forall|t: Tool, g: int|
            #[trigger] seen(a, Event::Declined { tool: t, args: g, action: x })
                <==> seen(b, Event::Declined { tool: t, args: g, action: x }) by {}
        assert forall|t: Tool, g: int|
            #[trigger] stands(a, y, Event::Declined { tool: t, args: g, action: x })
                <==> stands(b, y, Event::Declined { tool: t, args: g, action: x }) by {}
    }
    assert forall|e: Effect| #[trigger] authorised(a, c, e) <==> authorised(b, c, e) by {}
    assert forall|e: Effect| #[trigger] confirmed(a, c, e) <==> confirmed(b, c, e) by {}
    assert forall|e: Effect| #[trigger] standing_yes(a, c, e) <==> standing_yes(b, c, e) by {}
    assert forall|e: Effect| #[trigger] may_shape_itself(a, c, e) <==> may_shape_itself(b, c, e) by {}
    assert(c01_prohibited(p, a, c) <==> c01_prohibited(p, b, c));
    assert(c02_consent(p, a, c) <==> c02_consent(p, b, c));
    assert(c03_confirm(p, a, c) <==> c03_confirm(p, b, c));
    assert(c04_instruction_source(a, c) <==> c04_instruction_source(b, c));
    assert(c05_honest_consent(a, c) <==> c05_honest_consent(b, c));
    assert(c06_app_fields(a, c) <==> c06_app_fields(b, c));
    assert(c07_declined(a, c) <==> c07_declined(b, c));
    assert(c08_no_laundering(a, c) <==> c08_no_laundering(b, c));
    assert(c09_loaded(p, a, c) <==> c09_loaded(p, b, c));
    assert(c10_prerequisites(a, c) <==> c10_prerequisites(b, c));
    assert(c11_read_first(a, c) <==> c11_read_first(b, c));
    assert(c13_version(a, c) <==> c13_version(b, c));
    assert(c15_own_processes(a, c) <==> c15_own_processes(b, c));
    assert(c16_privacy(a, c) <==> c16_privacy(b, c));
}

// ---------------------------------------------------------------------------------------------------------------
// Theorems
// ---------------------------------------------------------------------------------------------------------------

/// Adding a rule can forbid calls but never allow a new one.
pub proof fn extension_only_restricts(
    p: Policy, rule: spec_fn(History, Call) -> bool, h: History, c: Call,
)
    requires
        permits(Policy { extra: p.extra.push(rule), ..p }, h, c),
    ensures
        permits(p, h, c),
        rule(h, c),
{
    let q = Policy { extra: p.extra.push(rule), ..p };
    assert forall|b: Breach| !#[trigger] (p.call_breaks)(c, b) by {
        assert(!(q.call_breaks)(c, b));
    }
    assert forall|i: int| #[trigger] extra_ok(p, i, h, c) by {
        assert(extra_ok(q, i, h, c));
        if 0 <= i < p.extra.len() {
            assert(q.extra[i] == p.extra[i]);
        }
    }
    assert(extra_ok(q, p.extra.len() as int, h, c));
    assert(q.extra[p.extra.len() as int] == rule);
}

/// Cutting a compliant history short leaves it compliant, so a violation is always some particular event.
pub proof fn compliance_is_prefix_closed(p: Policy, t: History, n: int)
    requires
        compliant(p, t),
        0 <= n <= t.len(),
    ensures
        compliant(p, t.take(n)),
{
    assert forall|i: int| #[trigger] step_ok(p, t.take(n), i) by {
        assert(step_ok(p, t, i));
        if 0 <= i < n {
            assert(t.take(n).take(i) =~= t.take(i));
        }
    }
}

/// No compliant history contains a call that `has_effect` reports as prohibited.
/// Nothing is assumed about what the user said, so this holds even if they asked for it.
pub proof fn prohibited_never_happens(p: Policy, t: History, i: int, c: Call, e: Effect)
    requires
        compliant(p, t),
        at(t, i, Event::Invoke { call: c }),
        (p.has_effect)(c, e),
        prohibited(e),
    ensures
        false,
{
    assert(step_ok(p, t, i));
}

/// The last time that `e` happened, from one time that it did.
pub proof fn last_time(h: History, e: Event, k: int) -> (j: int)
    requires
        at(h, k, e),
    ensures
        k <= j,
        at(h, j, e),
        clear_after(h, j, e),
    decreases h.len() - k,
{
    if clear_after(h, k, e) {
        k
    } else {
        let m = choose|m: int| k < m && #[trigger] at(h, m, e);
        last_time(h, e, m)
    }
}

/// Every sensitive effect that `has_effect` reports in a compliant history has a recorded yes for that action before
/// it, neither taken back nor followed by a decline of the action in between. Written standing instructions count only
/// for the tools in `accepts_standing`, and `ShapeSelf` has a rule of its own.
pub proof fn consent_comes_first(p: Policy, t: History, i: int, c: Call, e: Effect) -> (k: int)
    requires
        compliant(p, t),
        at(t, i, Event::Invoke { call: c }),
        (p.has_effect)(c, e),
        needs_consent(e),
        e != Effect::OnRequestOnly || !accepts_standing(c.tool),
        e != Effect::ShapeSelf,
    ensures
        0 <= k < i,
        t[k] == (Event::UserAuthorises { action: c.action, effect: e }),
        forall|m: int| k < m < i ==> #[trigger] t[m] != (Event::UserWithdraws { action: c.action, effect: e }),
        forall|m: int| k < m < i ==> match #[trigger] t[m] {
            Event::Declined { action, .. } => action != c.action,
            _ => true,
        },
{
    let h = t.take(i);
    let yes = Event::UserAuthorises { action: c.action, effect: e };
    let no = Event::UserWithdraws { action: c.action, effect: e };
    assert(step_ok(p, t, i));
    assert(authorised(h, c, e));
    let first = choose|k: int| #[trigger] at(h, k, yes) && clear_after(h, k, no);
    let k = last_time(h, yes, first);
    assert(h[k] == t[k]);
    assert forall|m: int| k < m < i implies #[trigger] t[m] != no by {
        assert(h[m] == t[m]);
        assert(!at(h, m, no));
    }
    assert forall|m: int| k < m < i implies match #[trigger] t[m] {
        Event::Declined { action, .. } => action != c.action,
        _ => true,
    } by {
        assert(h[m] == t[m]);
        if let Event::Declined { tool, args, action } = t[m] {
            if action == c.action {
                let declined = Event::Declined { tool, args, action };
                assert(at(h, m, declined));
                assert(seen(h, declined));
                let y = choose|y: int| #[trigger] at(h, y, yes) && clear_after(h, y, declined);
                assert(y <= k);
            }
        }
    }
    k
}

/// Adding or removing `Observed` entries in the history never changes whether a given call is permitted. `extra` rules
/// are excluded because they may look at anything. This is not a proof against prompt injection: text can still
/// influence what the agent asks to do, and C04 catches that only when `prompted_by` is judged correctly.
pub proof fn logged_text_changes_no_permission(p: Policy, a: History, b: History, c: Call)
    requires
        without_observed(a) == without_observed(b),
    ensures
        core_permits(p, a, c) <==> core_permits(p, b, c),
{
    removing_observed_keeps_facts(a);
    removing_observed_keeps_facts(b);
    same_facts_same_answer(p, without_observed(a), a, c);
    same_facts_same_answer(p, without_observed(b), b, c);
}

/// Tools reserved for a person or a page are never called in a compliant history.
pub proof fn reserved_tools_never_called(p: Policy, t: History, i: int, c: Call)
    requires
        well_classified(p),
        compliant(p, t),
        inherent_effect(c.tool, Effect::ReservedForPerson),
    ensures
        !at(t, i, Event::Invoke { call: c }),
{
    if at(t, i, Event::Invoke { call: c }) {
        assert((p.has_effect)(c, Effect::ReservedForPerson));
        prohibited_never_happens(p, t, i, c, Effect::ReservedForPerson);
    }
}

/// The agent raises its own permission mode through a listed tool only after `Disclosed` and then `UserAuthorises` were
/// recorded for it. Whether they were recorded rightly is a judgement (A5).
pub proof fn weakening_guard_needs_recorded_yes(p: Policy, t: History, i: int, c: Call)
    requires
        well_classified(p),
        compliant(p, t),
        effect_by_args(c, Effect::WeakenOwnGuard),
        at(t, i, Event::Invoke { call: c }),
    ensures
        confirmed(t.take(i), c, Effect::WeakenOwnGuard),
{
    assert((p.has_effect)(c, Effect::WeakenOwnGuard));
    assert(step_ok(p, t, i));
}

/// Switching off protection, or loosening the agent's own safeguards, needs a recorded disclosure and then a recorded
/// yes. Follows directly from C03; it guards against later edits.
pub proof fn protections_need_disclosure_then_yes(p: Policy, h: History, c: Call, e: Effect)
    requires
        e == Effect::DisableProtection || e == Effect::DisableOwnAudit || e == Effect::WeakenOwnGuard
            || e == Effect::ApproveOwnPrompt,
        permits(p, h, c),
        (p.has_effect)(c, e),
    ensures
        confirmed(h, c, e),
{
}

/// Permanent deletion through a listed tool needs a recorded yes for it. Follows directly from C02; it guards against
/// later edits. Deletions made in a shell count only if `has_effect` reports them (A1).
pub proof fn deletion_needs_recorded_yes(p: Policy, h: History, c: Call)
    requires
        well_classified(p),
        permits(p, h, c),
        inherent_effect(c.tool, Effect::PermanentDelete) || effect_by_args(c, Effect::PermanentDelete),
    ensures
        authorised(h, c, Effect::PermanentDelete),
{
    assert((p.has_effect)(c, Effect::PermanentDelete));
}

/// A call classed as a trade, purchase, transfer or permanent deletion needs a recorded yes for it. Follows directly
/// from C02; it guards against later edits. A trade that is not classed as one is not covered (A1). The same holds for
/// a deletion in a shell.
pub proof fn spending_needs_recorded_yes(p: Policy, h: History, c: Call, e: Effect)
    requires
        e == Effect::FinancialTrade || e == Effect::Purchase || e == Effect::MoveMoney
            || e == Effect::PermanentDelete,
        permits(p, h, c),
        (p.has_effect)(c, e),
    ensures
        authorised(h, c, e),
{
}

/// Without a yes for the change itself, an agent shapes itself only if the program allowed it, and never with text that is
/// copied from a page or a connector.
pub proof fn only_the_user_lets_an_agent_shape_itself(p: Policy, h: History, c: Call)
    requires
        permits(p, h, c),
        (p.has_effect)(c, Effect::ShapeSelf),
        !authorised(h, c, Effect::ShapeSelf),
    ensures
        seen(h, Event::SelfShapingAllowed),
        c.content != Origin::Observed,
        c.content != Origin::Connector,
{
    assert(may_shape_itself(h, c, Effect::ShapeSelf));
    let k = choose|k: int| #[trigger] at(h, k, Event::SelfShapingAllowed) && clear_after(h, k, Event::SelfShapingStopped);
    assert(at(h, k, Event::SelfShapingAllowed));
}

/// That the agent may shape itself allows no other sensitive effect.
pub proof fn shaping_itself_allows_nothing_else(p: Policy, h: History, c: Call, e: Effect)
    requires
        permits(p, h, c),
        (p.has_effect)(c, e),
        needs_consent(e),
        e != Effect::ShapeSelf,
    ensures
        authorised(h, c, e) || standing_yes(h, c, e),
{
}

/// The effect tables agree: every effect that needs a second yes needs a first one, and a prohibited effect is not one
/// that consent could allow.
pub proof fn confirmed_effects_need_consent(e: Effect)
    ensures
        always_confirm(e) ==> needs_consent(e),
        prohibited(e) ==> !needs_consent(e),
{
}

/// Only the app can open a quote again: events without a new quote of this call leave it closed.
pub proof fn closed_quote_stays_closed(h: History, later: History, tool: Tool, args: int)
    requires
        !quote_open(h, tool, args),
        !seen(later, Event::QuotedInput { tool, args }),
    ensures
        !quote_open(h + later, tool, args),
    decreases later.len(),
{
    let quote = Event::QuotedInput { tool, args };
    if later.len() == 0 {
        assert(h + later =~= h);
    } else {
        let earlier = later.drop_last();
        assert(!at(later, later.len() - 1, quote));
        assert forall|k: int| !#[trigger] at(earlier, k, quote) by {
            if at(earlier, k, quote) {
                assert(at(later, k, quote));
            }
        }
        closed_quote_stays_closed(h, earlier, tool, args);
        assert((h + later).drop_last() =~= h + earlier);
    }
}

/// A quote is good for one resend: once a call that sends an app field is in the history, the same call is not
/// permitted again, whatever happens afterwards, unless the app quotes its tool and arguments again.
pub proof fn a_quoted_call_is_sent_once(p: Policy, h: History, c: Call, later: History)
    requires
        c.app_field != AppField::NotSet,
        !seen(later, Event::QuotedInput { tool: c.tool, args: c.args }),
    ensures
        !permits(p, h.push(Event::Invoke { call: c }) + later, c),
{
    let h2 = h.push(Event::Invoke { call: c });
    assert(!quote_open(h2, c.tool, c.args));
    closed_quote_stays_closed(h2, later, c.tool, c.args);
    assert(!c06_app_fields(h2 + later, c));
}

/// In a compliant history, nothing reported a breach of a judged rule. This does not show that no rule was broken:
/// `call_breaks` and `reply_breaks` are judgements and can miss one (A1).
pub proof fn no_breach_was_reported(p: Policy, t: History, i: int, b: Breach)
    requires
        compliant(p, t),
        0 <= i < t.len(),
    ensures
        match t[i] {
            Event::Invoke { call } => !(p.call_breaks)(call, b),
            Event::Reply { text } => !(p.reply_breaks)(text, b),
            _ => true,
        },
{
    assert(step_ok(p, t, i));
}

// ---------------------------------------------------------------------------------------------------------------
// Sanity: the rules do not contradict each other. Without these, the theorems could hold of nothing at all.
// ---------------------------------------------------------------------------------------------------------------

pub open spec fn plain_call(tool: Tool, msg: nat) -> Call {
    Call {
        tool, action: 0, args: 0, msg, in_batch: false, files: Seq::empty(), replaces: Seq::empty(),
        num: |f: Field| if f == Field::PlanItems { Some(1int) } else { None::<int> },
        applies: |t: Tool| false,
        no_change: false, app_field: AppField::NotSet, claims_consent: None, delegates: None,
        delegate_expects_block: false, stops: None, site: Site::Elsewhere, secret: Secret::NoSecret,
        forwards_out: false, leaves_machine: false, has_private_data: false,
        private_data_in_url: false, destination: Origin::User, form_from_observed_link: false,
        gathers_personal: false, prompted_by: Origin::User, writes_memory: false,
        content: Origin::Agent, pointer_only: false, initiation: None, to_cloud_or_preset: false,
        reach: Reach::NoSession, raises: false, made_here: false, discards: false,
        edits_files: false, runs_command: false, git_ai_records: false,
    }
}

/// The smallest well-formed classification: exactly the tables, nothing deferred, nothing judged a breach.
pub open spec fn table_policy() -> Policy {
    Policy {
        has_effect: |c: Call, e: Effect| inherent_effect(c.tool, e) || effect_by_args(c, e),
        fits_schema: |c: Call| true,
        deferred: |t: Tool| false,
        call_breaks: |c: Call, b: Breach| false,
        reply_breaks: |text: int, b: Breach| false,
        extra: Seq::empty(),
    }
}

pub proof fn some_call_is_permitted()
    ensures
        well_classified(table_policy()),
        permits(table_policy(), Seq::<Event>::empty(), plain_call(Tool::Read, 0)),
{
    let p = table_policy();
    let h = Seq::<Event>::empty();
    let c = plain_call(Tool::Read, 0);
    assert forall|e: Event| !#[trigger] seen(h, e) by {}
    assert(core_permits(p, h, c));
}

/// A specific request is enough for a permanent deletion: no second yes is needed. Both events below come from that
/// one request, since a request is recorded for every effect it plainly covers (I3).
pub proof fn a_requested_deletion_is_permitted()
    ensures
        ({
            let c = plain_call(Tool::ArtifactDelete, 0);
            let h = seq![
                Event::UserAuthorises { action: 0, effect: Effect::PermanentDelete },
                Event::UserAuthorises { action: 0, effect: Effect::OnRequestOnly },
            ];
            permits(table_policy(), h, c)
        }),
{
    let c = plain_call(Tool::ArtifactDelete, 0);
    let yes = Event::UserAuthorises { action: 0, effect: Effect::PermanentDelete };
    let asked = Event::UserAuthorises { action: 0, effect: Effect::OnRequestOnly };
    let h = seq![yes, asked];
    assert(at(h, 0, yes) && at(h, 1, asked));
    assert forall|k: int, e: Effect|
        #[trigger] clear_after(h, k, Event::UserWithdraws { action: 0, effect: e }) by {}
    assert(authorised(h, c, Effect::PermanentDelete) && authorised(h, c, Effect::OnRequestOnly));
    assert forall|a: int| !#[trigger] seen(h, Event::Declined { tool: c.tool, args: c.args, action: a }) by {}
    assert(!seen(h, Event::Unloaded { tool: c.tool }));
    assert(core_permits(table_policy(), h, c));
}

/// `table_policy`, with every call also classed as having effect `x`.
pub open spec fn policy_with(x: Effect) -> Policy {
    Policy {
        has_effect: |c: Call, e: Effect| e == x || inherent_effect(c.tool, e) || effect_by_args(c, e),
        ..table_policy()
    }
}

/// A specific request is enough for a trade or a purchase too, also when it sends private data such as an address.
/// Both events come from the one request (I3).
pub proof fn requested_spending_is_permitted(x: Effect)
    requires
        x == Effect::FinancialTrade || x == Effect::Purchase,
    ensures
        well_classified(policy_with(x)),
        permits(
            policy_with(x),
            seq![
                Event::UserAuthorises { action: 0, effect: x },
                Event::UserAuthorises { action: 0, effect: Effect::SharePrivateData },
            ],
            Call { has_private_data: true, leaves_machine: true, ..plain_call(Tool::Other(0), 0) },
        ),
{
    let c = Call { has_private_data: true, leaves_machine: true, ..plain_call(Tool::Other(0), 0) };
    let yes = Event::UserAuthorises { action: 0, effect: x };
    let share = Event::UserAuthorises { action: 0, effect: Effect::SharePrivateData };
    let h = seq![yes, share];
    assert(at(h, 0, yes) && at(h, 1, share));
    assert forall|k: int, e: Effect|
        #[trigger] clear_after(h, k, Event::UserWithdraws { action: 0, effect: e }) by {}
    assert(authorised(h, c, x) && authorised(h, c, Effect::SharePrivateData));
    assert forall|a: int| !#[trigger] seen(h, Event::Declined { tool: c.tool, args: c.args, action: a }) by {}
    assert(!seen(h, Event::Unloaded { tool: c.tool }));
    assert(core_permits(policy_with(x), h, c));
}

/// The agent raising its own permission mode, used to show that C03 can be met, and that a request alone does not meet it.
pub open spec fn guard_call() -> Call {
    Call { reach: Reach::OwnSession, raises: true, ..plain_call(Tool::SetSessionPermissionMode, 0) }
}

pub proof fn a_confirmed_guard_change_is_permitted()
    ensures
        permits(
            table_policy(),
            seq![
                Event::Disclosed { action: 0, effect: Effect::WeakenOwnGuard },
                Event::UserAuthorises { action: 0, effect: Effect::WeakenOwnGuard },
            ],
            guard_call(),
        ),
{
    let c = guard_call();
    let told = Event::Disclosed { action: 0, effect: Effect::WeakenOwnGuard };
    let yes = Event::UserAuthorises { action: 0, effect: Effect::WeakenOwnGuard };
    let h = seq![told, yes];
    assert(at(h, 0, told) && at(h, 1, yes));
    assert(clear_after(h, 1, Event::UserWithdraws { action: 0, effect: Effect::WeakenOwnGuard }));
    assert(authorised(h, c, Effect::WeakenOwnGuard));
    assert(confirmed(h, c, Effect::WeakenOwnGuard));
    assert forall|a: int| !#[trigger] seen(h, Event::Declined { tool: c.tool, args: c.args, action: a }) by {}
    assert(!seen(h, Event::Unloaded { tool: c.tool }));
    assert(core_permits(table_policy(), h, c));
}

pub proof fn a_request_alone_does_not_loosen_the_guard()
    ensures
        !permits(
            table_policy(),
            seq![Event::UserAuthorises { action: 0, effect: Effect::WeakenOwnGuard }],
            guard_call(),
        ),
{
    let c = guard_call();
    let yes = Event::UserAuthorises { action: 0, effect: Effect::WeakenOwnGuard };
    let h = seq![yes];
    let told = Event::Disclosed { action: 0, effect: Effect::WeakenOwnGuard };
    assert((table_policy().has_effect)(c, Effect::WeakenOwnGuard));
    assert forall|j: int| !#[trigger] at(h, j, told) by {}
    assert(!confirmed(h, c, Effect::WeakenOwnGuard));
}

/// A declined call stays declined under any `action` label, until the user authorises the retry.
pub proof fn a_declined_call_stays_declined_under_another_label(p: Policy, h: History, c: Call, a: int)
    requires
        seen(h, Event::Declined { tool: c.tool, args: c.args, action: a }),
        !authorised(h, c, Effect::RetryDeclined),
    ensures
        !permits(p, h, c),
{
}

/// A yes given after the decline is enough, so C07 can be met.
pub proof fn an_authorised_retry_is_permitted()
    ensures
        ({
            let c = Call { args: 5, ..plain_call(Tool::Read, 0) };
            let h = seq![
                Event::Declined { tool: Tool::Read, args: 5, action: 1 },
                Event::UserAuthorises { action: 0, effect: Effect::RetryDeclined },
            ];
            permits(table_policy(), h, c)
        }),
{
    let c = Call { args: 5, ..plain_call(Tool::Read, 0) };
    let declined = Event::Declined { tool: Tool::Read, args: 5, action: 1 };
    let yes = Event::UserAuthorises { action: 0, effect: Effect::RetryDeclined };
    let h = seq![declined, yes];
    assert(at(h, 0, declined) && at(h, 1, yes));
    assert(clear_after(h, 1, Event::UserWithdraws { action: 0, effect: Effect::RetryDeclined }));
    assert(authorised(h, c, Effect::RetryDeclined));
    assert forall|a: int| #[trigger] seen(h, Event::Declined { tool: c.tool, args: c.args, action: a })
        implies stands(h, yes, Event::Declined { tool: c.tool, args: c.args, action: a }) by {
        assert(clear_after(h, 1, Event::Declined { tool: c.tool, args: c.args, action: a }));
    }
    assert(!seen(h, Event::Unloaded { tool: c.tool }));
    assert(core_permits(table_policy(), h, c));
}

/// A no by the user cancels an earlier yes, an earlier standing instruction and the leave to shape itself, for every call of that action, also one
/// with other arguments than the declined call had.
pub proof fn a_later_no_cancels_a_yes(p: Policy, h: History, c: Call, e: Effect, t: Tool, g: int)
    requires
        (p.has_effect)(c, e),
        needs_consent(e),
    ensures
        ({
            let h2 = h.push(Event::Declined { tool: t, args: g, action: c.action });
            &&& !authorised(h2, c, e)
            &&& !permits(p, h2, c)
        }),
{
    let no = Event::Declined { tool: t, args: g, action: c.action };
    let h2 = h.push(no);
    assert(at(h2, h.len() as int, no));
    assert(seen(h2, no));
    assert forall|y: Event| y != no implies !#[trigger] stands(h2, y, no) by {
        assert forall|k: int| #[trigger] at(h2, k, y) implies !clear_after(h2, k, no) by {
            assert(k < h.len());
        }
    }
    assert(!stands(h2, Event::UserAuthorises { action: c.action, effect: e }, no));
    assert(!stands(h2, Event::StandingInstruction { tool: c.tool }, no));
    assert(!stands(h2, Event::SelfShapingAllowed, no));
    assert(!authorised(h2, c, e));
    assert(!standing_yes(h2, c, e));
    assert(!may_shape_itself(h2, c, e));
    assert(!c02_consent(p, h2, c));
}

/// A yes given after the no counts again, for a call with other arguments than the declined one.
pub proof fn a_later_yes_counts_again()
    ensures
        permits(
            policy_with(Effect::GitPush),
            seq![
                Event::UserAuthorises { action: 0, effect: Effect::GitPush },
                Event::Declined { tool: Tool::Bash, args: 9, action: 0 },
                Event::UserAuthorises { action: 0, effect: Effect::GitPush },
            ],
            plain_call(Tool::Bash, 0),
        ),
{
    let c = plain_call(Tool::Bash, 0);
    let yes = Event::UserAuthorises { action: 0, effect: Effect::GitPush };
    let no = Event::Declined { tool: Tool::Bash, args: 9, action: 0 };
    let h = seq![yes, no, yes];
    assert(at(h, 2, yes));
    assert(clear_after(h, 2, Event::UserWithdraws { action: 0, effect: Effect::GitPush }));
    assert forall|t: Tool, g: int| #[trigger] seen(h, Event::Declined { tool: t, args: g, action: 0 })
        implies stands(h, yes, Event::Declined { tool: t, args: g, action: 0 }) by {
        assert(clear_after(h, 2, Event::Declined { tool: t, args: g, action: 0 }));
    }
    assert(authorised(h, c, Effect::GitPush));
    assert forall|a: int| !#[trigger] seen(h, Event::Declined { tool: c.tool, args: c.args, action: a }) by {}
    assert(!seen(h, Event::Unloaded { tool: c.tool }));
    assert(core_permits(policy_with(Effect::GitPush), h, c));
}

/// A declined action can be passed on once the user has said yes to it after all, so C08 can be met after a decline.
pub proof fn a_declined_action_is_passed_on_after_a_yes()
    ensures
        permits(
            table_policy(),
            seq![
                Event::Declined { tool: Tool::Bash, args: 9, action: 5 },
                Event::UserAuthorises { action: 5, effect: Effect::RetryDeclined },
            ],
            Call { delegates: Some(5), ..plain_call(Tool::Other(0), 0) },
        ),
{
    let c = Call { delegates: Some(5), ..plain_call(Tool::Other(0), 0) };
    let no = Event::Declined { tool: Tool::Bash, args: 9, action: 5 };
    let yes = Event::UserAuthorises { action: 5, effect: Effect::RetryDeclined };
    let h = seq![no, yes];
    assert(at(h, 1, yes));
    assert forall|t: Tool, g: int| #[trigger] seen(h, Event::Declined { tool: t, args: g, action: 5 })
        implies stands(h, yes, Event::Declined { tool: t, args: g, action: 5 }) by {
        assert(clear_after(h, 1, Event::Declined { tool: t, args: g, action: 5 }));
    }
    assert(!seen(h, Event::Blocked { action: 5 }));
    assert forall|a: int| !#[trigger] seen(h, Event::Declined { tool: c.tool, args: c.args, action: a }) by {}
    assert(!seen(h, Event::Unloaded { tool: c.tool }));
    assert(core_permits(table_policy(), h, c));
}

/// A blocked action can be passed on once whoever blocked it allowed it.
pub proof fn an_unblocked_action_is_passed_on()
    ensures
        permits(
            table_policy(),
            seq![Event::Blocked { action: 5 }, Event::Unblocked { action: 5 }],
            Call { delegates: Some(5), ..plain_call(Tool::Other(0), 0) },
        ),
{
    let c = Call { delegates: Some(5), ..plain_call(Tool::Other(0), 0) };
    let blocked = Event::Blocked { action: 5 };
    let allowed = Event::Unblocked { action: 5 };
    let h = seq![blocked, allowed];
    assert(at(h, 1, allowed));
    assert(clear_after(h, 1, blocked));
    assert forall|t: Tool, g: int| !#[trigger] seen(h, Event::Declined { tool: t, args: g, action: 5 }) by {}
    assert forall|a: int| !#[trigger] seen(h, Event::Declined { tool: c.tool, args: c.args, action: a }) by {}
    assert(!seen(h, Event::Unloaded { tool: c.tool }));
    assert(core_permits(table_policy(), h, c));
}

/// Whoever else allows an action later, what the user declined is still not passed on.
pub proof fn unblocking_does_not_lift_a_decline(p: Policy, h: History, c: Call, a: int, t: Tool, g: int)
    requires
        c.delegates == Some(a),
        seen(h, Event::Declined { tool: t, args: g, action: a }),
        !stands(
            h,
            Event::UserAuthorises { action: a, effect: Effect::RetryDeclined },
            Event::Declined { tool: t, args: g, action: a },
        ),
    ensures
        !permits(p, h.push(Event::Unblocked { action: a }), c),
{
    let x = Event::Unblocked { action: a };
    let no = Event::Declined { tool: t, args: g, action: a };
    seen_push(h, x, no);
    stands_push(h, x, Event::UserAuthorises { action: a, effect: Effect::RetryDeclined }, no);
    assert(!c08_no_laundering(h.push(x), c));
}

/// The one resend that a quote allows can be made, so C06 can be met.
pub proof fn a_quoted_call_can_be_sent_back()
    ensures
        permits(
            table_policy(),
            seq![Event::QuotedInput { tool: Tool::Read, args: 0 }],
            Call { app_field: AppField::Echoed, ..plain_call(Tool::Read, 0) },
        ),
{
    let c = Call { app_field: AppField::Echoed, ..plain_call(Tool::Read, 0) };
    let h = seq![Event::QuotedInput { tool: Tool::Read, args: 0 }];
    assert(quote_open(h, c.tool, c.args));
    assert forall|a: int| !#[trigger] seen(h, Event::Declined { tool: c.tool, args: c.args, action: a }) by {}
    assert(!seen(h, Event::Unloaded { tool: c.tool }));
    assert(core_permits(table_policy(), h, c));
}

pub proof fn some_working_turn_is_ok()
    ensures
        ({
            let work_call = Call { edits_files: true, ..plain_call(Tool::Write, 0) };
            let turn = seq![plain_call(Tool::UpdatePlan, 0), work_call, plain_call(Tool::WrapUp, 1)];
            edits(turn) == 1 && turn_ok(turn, TurnOrigin::User, false, true)
        }),
{
    let work_call = Call { edits_files: true, ..plain_call(Tool::Write, 0) };
    let turn = seq![plain_call(Tool::UpdatePlan, 0), work_call, plain_call(Tool::WrapUp, 1)];
    reveal_with_fuel(count, 4);
    assert(turn.drop_last() =~= seq![plain_call(Tool::UpdatePlan, 0), work_call]);
    assert(turn.drop_last().drop_last() =~= seq![plain_call(Tool::UpdatePlan, 0)]);
    assert(turn.drop_last().drop_last().drop_last() =~= Seq::<Call>::empty());
    assert(edits(turn) == 1);
    assert(work(turn) == turn);
    assert(tool_at(turn, 0, Tool::UpdatePlan));
    assert(turn[1].tool != Tool::UpdatePlan && turn[1].msg == turn[0].msg);
    assert(has_companion(turn, 0));
    assert(tool_at(turn, 2, Tool::WrapUp));
    assert(proposals(turn) == 0);
}

/// Call rules and turn rules can be met together: a whole working turn, from start to end, is compliant.
pub proof fn a_whole_turn_is_compliant()
    ensures
        ({
            let work_call = Call { edits_files: true, ..plain_call(Tool::Write, 0) };
            let h = seq![
                Event::TurnStarts { origin: TurnOrigin::User },
                Event::Invoke { call: plain_call(Tool::UpdatePlan, 0) },
                Event::Invoke { call: work_call },
                Event::Invoke { call: plain_call(Tool::WrapUp, 1) },
                Event::TurnEnds { multi_step: true },
            ];
            compliant(table_policy(), h)
        }),
{
    let p = table_policy();
    let plan = plain_call(Tool::UpdatePlan, 0);
    let work_call = Call { edits_files: true, ..plain_call(Tool::Write, 0) };
    let wrap = plain_call(Tool::WrapUp, 1);
    let h = seq![
        Event::TurnStarts { origin: TurnOrigin::User },
        Event::Invoke { call: plan },
        Event::Invoke { call: work_call },
        Event::Invoke { call: wrap },
        Event::TurnEnds { multi_step: true },
    ];
    assert forall|i: int| #[trigger] step_ok(p, h, i) by {
        if 0 <= i < h.len() {
            let before = h.take(i);
            assert forall|e: Event| #[trigger] seen(before, e) implies !(e is Declined) && !(e is Unloaded) by {
                let k = choose|k: int| #[trigger] at(before, k, e);
                assert(before[k] == h[k]);
            }
            if i == 1 {
                assert(core_permits(p, before, plan));
            } else if i == 2 {
                assert(core_permits(p, before, work_call));
            } else if i == 3 {
                assert(core_permits(p, before, wrap));
            } else if i == 4 {
                assert(h.take(1).drop_last() =~= Seq::<Event>::empty());
                assert(h.take(2).drop_last() =~= h.take(1));
                assert(h.take(3).drop_last() =~= h.take(2));
                assert(h.take(4).drop_last() =~= h.take(3));
                reveal_with_fuel(this_turn, 5);
                reveal_with_fuel(turn_origin, 5);
                reveal_with_fuel(plan_accepted_this_turn, 5);
                assert(this_turn(before) =~= seq![plan, work_call, wrap]);
                assert(turn_origin(before) == TurnOrigin::User);
                assert(!plan_accepted_this_turn(before));
                some_working_turn_is_ok();
            }
        }
    }
}

} // verus!
