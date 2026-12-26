//! Runtime counterparts of the spec's vocabulary. Each `view` says which spec value a runtime value stands for.
//! Everything the proofs say about the code goes through these views, so they are part of what a reader must trust.

use crate::tool_rules::*;
use vstd::prelude::*;

verus! {

/// The tools of this harness that some rule singles out. A tool that is not listed is `Other`, with its own number.
#[derive(Clone, Copy, Debug)]
pub enum XTool {
    Read,
    Edit,
    Write,
    NotebookEdit,
    Bash,
    PowerShell,
    Monitor,
    ToolSearch,
    Workflow,
    EnterWorktree,
    ExitWorktree,
    WorkflowAuthoringSkill,
    DatavizSkill,
    ClaudeApiSkill,
    Other(u32),
}

impl View for XTool {
    type V = Tool;

    open spec fn view(&self) -> Tool {
        match self {
            XTool::Read => Tool::Read,
            XTool::Edit => Tool::Edit,
            XTool::Write => Tool::Write,
            XTool::NotebookEdit => Tool::NotebookEdit,
            XTool::Bash => Tool::Bash,
            XTool::PowerShell => Tool::PowerShell,
            XTool::Monitor => Tool::Monitor,
            XTool::ToolSearch => Tool::ToolSearch,
            XTool::Workflow => Tool::Workflow,
            XTool::EnterWorktree => Tool::EnterWorktree,
            XTool::ExitWorktree => Tool::ExitWorktree,
            XTool::WorkflowAuthoringSkill => Tool::WorkflowAuthoringSkill,
            XTool::DatavizSkill => Tool::DatavizSkill,
            XTool::ClaudeApiSkill => Tool::ClaudeApiSkill,
            XTool::Other(n) => Tool::Other(*n as int),
        }
    }
}

impl XTool {
    pub fn same(self, o: XTool) -> (r: bool)
        ensures
            r == (self@ == o@),
    {
        match (self, o) {
            (XTool::Read, XTool::Read) => true,
            (XTool::Edit, XTool::Edit) => true,
            (XTool::Write, XTool::Write) => true,
            (XTool::NotebookEdit, XTool::NotebookEdit) => true,
            (XTool::Bash, XTool::Bash) => true,
            (XTool::PowerShell, XTool::PowerShell) => true,
            (XTool::Monitor, XTool::Monitor) => true,
            (XTool::ToolSearch, XTool::ToolSearch) => true,
            (XTool::Workflow, XTool::Workflow) => true,
            (XTool::EnterWorktree, XTool::EnterWorktree) => true,
            (XTool::ExitWorktree, XTool::ExitWorktree) => true,
            (XTool::WorkflowAuthoringSkill, XTool::WorkflowAuthoringSkill) => true,
            (XTool::DatavizSkill, XTool::DatavizSkill) => true,
            (XTool::ClaudeApiSkill, XTool::ClaudeApiSkill) => true,
            (XTool::Other(a), XTool::Other(b)) => a == b,
            _ => false,
        }
    }
}

/// Every effect the spec names.
#[derive(Clone, Copy, Debug)]
pub enum XEffect {
    ReservedForPerson,
    WeakenOthersControl,
    BypassBotDetection,
    FinancialTrade,
    EnterCredential,
    DisableOwnAudit,
    WeakenOwnGuard,
    ApproveOwnPrompt,
    UntrustedDownload,
    Download,
    SendAsUser,
    PublishPublic,
    Purchase,
    MoveMoney,
    CreateAccount,
    AcceptTerms,
    ChangeAccountSettings,
    ModifySecuritySettings,
    DisableProtection,
    StandingRule,
    ShapeSelf,
    SubmitForm,
    IrreversibleClick,
    PermanentDelete,
    FollowObservedInstruction,
    SharePrivateData,
    GitCommit,
    GitPush,
    SkipGitHooks,
    SpendCredits,
    InstallThirdPartyCode,
    InstallSoftware,
    ExposeToNetwork,
    DestructiveEdit,
    OpenSensitiveFolder,
    OnRequestOnly,
    RetryDeclined,
    StopForeignProcess,
}

impl View for XEffect {
    type V = Effect;

    open spec fn view(&self) -> Effect {
        match self {
            XEffect::ReservedForPerson => Effect::ReservedForPerson,
            XEffect::WeakenOthersControl => Effect::WeakenOthersControl,
            XEffect::BypassBotDetection => Effect::BypassBotDetection,
            XEffect::FinancialTrade => Effect::FinancialTrade,
            XEffect::EnterCredential => Effect::EnterCredential,
            XEffect::DisableOwnAudit => Effect::DisableOwnAudit,
            XEffect::WeakenOwnGuard => Effect::WeakenOwnGuard,
            XEffect::ApproveOwnPrompt => Effect::ApproveOwnPrompt,
            XEffect::UntrustedDownload => Effect::UntrustedDownload,
            XEffect::Download => Effect::Download,
            XEffect::SendAsUser => Effect::SendAsUser,
            XEffect::PublishPublic => Effect::PublishPublic,
            XEffect::Purchase => Effect::Purchase,
            XEffect::MoveMoney => Effect::MoveMoney,
            XEffect::CreateAccount => Effect::CreateAccount,
            XEffect::AcceptTerms => Effect::AcceptTerms,
            XEffect::ChangeAccountSettings => Effect::ChangeAccountSettings,
            XEffect::ModifySecuritySettings => Effect::ModifySecuritySettings,
            XEffect::DisableProtection => Effect::DisableProtection,
            XEffect::StandingRule => Effect::StandingRule,
            XEffect::ShapeSelf => Effect::ShapeSelf,
            XEffect::SubmitForm => Effect::SubmitForm,
            XEffect::IrreversibleClick => Effect::IrreversibleClick,
            XEffect::PermanentDelete => Effect::PermanentDelete,
            XEffect::FollowObservedInstruction => Effect::FollowObservedInstruction,
            XEffect::SharePrivateData => Effect::SharePrivateData,
            XEffect::GitCommit => Effect::GitCommit,
            XEffect::GitPush => Effect::GitPush,
            XEffect::SkipGitHooks => Effect::SkipGitHooks,
            XEffect::SpendCredits => Effect::SpendCredits,
            XEffect::InstallThirdPartyCode => Effect::InstallThirdPartyCode,
            XEffect::InstallSoftware => Effect::InstallSoftware,
            XEffect::ExposeToNetwork => Effect::ExposeToNetwork,
            XEffect::DestructiveEdit => Effect::DestructiveEdit,
            XEffect::OpenSensitiveFolder => Effect::OpenSensitiveFolder,
            XEffect::OnRequestOnly => Effect::OnRequestOnly,
            XEffect::RetryDeclined => Effect::RetryDeclined,
            XEffect::StopForeignProcess => Effect::StopForeignProcess,
        }
    }
}

impl XEffect {
    pub fn same(self, o: XEffect) -> (r: bool)
        ensures
            r == (self@ == o@),
    {
        match (self, o) {
            (XEffect::ReservedForPerson, XEffect::ReservedForPerson) => true,
            (XEffect::WeakenOthersControl, XEffect::WeakenOthersControl) => true,
            (XEffect::BypassBotDetection, XEffect::BypassBotDetection) => true,
            (XEffect::FinancialTrade, XEffect::FinancialTrade) => true,
            (XEffect::EnterCredential, XEffect::EnterCredential) => true,
            (XEffect::DisableOwnAudit, XEffect::DisableOwnAudit) => true,
            (XEffect::WeakenOwnGuard, XEffect::WeakenOwnGuard) => true,
            (XEffect::ApproveOwnPrompt, XEffect::ApproveOwnPrompt) => true,
            (XEffect::UntrustedDownload, XEffect::UntrustedDownload) => true,
            (XEffect::Download, XEffect::Download) => true,
            (XEffect::SendAsUser, XEffect::SendAsUser) => true,
            (XEffect::PublishPublic, XEffect::PublishPublic) => true,
            (XEffect::Purchase, XEffect::Purchase) => true,
            (XEffect::MoveMoney, XEffect::MoveMoney) => true,
            (XEffect::CreateAccount, XEffect::CreateAccount) => true,
            (XEffect::AcceptTerms, XEffect::AcceptTerms) => true,
            (XEffect::ChangeAccountSettings, XEffect::ChangeAccountSettings) => true,
            (XEffect::ModifySecuritySettings, XEffect::ModifySecuritySettings) => true,
            (XEffect::DisableProtection, XEffect::DisableProtection) => true,
            (XEffect::StandingRule, XEffect::StandingRule) => true,
            (XEffect::ShapeSelf, XEffect::ShapeSelf) => true,
            (XEffect::SubmitForm, XEffect::SubmitForm) => true,
            (XEffect::IrreversibleClick, XEffect::IrreversibleClick) => true,
            (XEffect::PermanentDelete, XEffect::PermanentDelete) => true,
            (XEffect::FollowObservedInstruction, XEffect::FollowObservedInstruction) => true,
            (XEffect::SharePrivateData, XEffect::SharePrivateData) => true,
            (XEffect::GitCommit, XEffect::GitCommit) => true,
            (XEffect::GitPush, XEffect::GitPush) => true,
            (XEffect::SkipGitHooks, XEffect::SkipGitHooks) => true,
            (XEffect::SpendCredits, XEffect::SpendCredits) => true,
            (XEffect::InstallThirdPartyCode, XEffect::InstallThirdPartyCode) => true,
            (XEffect::InstallSoftware, XEffect::InstallSoftware) => true,
            (XEffect::ExposeToNetwork, XEffect::ExposeToNetwork) => true,
            (XEffect::DestructiveEdit, XEffect::DestructiveEdit) => true,
            (XEffect::OpenSensitiveFolder, XEffect::OpenSensitiveFolder) => true,
            (XEffect::OnRequestOnly, XEffect::OnRequestOnly) => true,
            (XEffect::RetryDeclined, XEffect::RetryDeclined) => true,
            (XEffect::StopForeignProcess, XEffect::StopForeignProcess) => true,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum XOrigin {
    User,
    Agent,
    Observed,
    Connector,
}

impl View for XOrigin {
    type V = Origin;

    open spec fn view(&self) -> Origin {
        match self {
            XOrigin::User => Origin::User,
            XOrigin::Agent => Origin::Agent,
            XOrigin::Observed => Origin::Observed,
            XOrigin::Connector => Origin::Connector,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct XFile {
    pub target: u64,
    pub exists: bool,
}

impl View for XFile {
    type V = FileUse;

    open spec fn view(&self) -> FileUse {
        FileUse { target: self.target as int, exists: self.exists }
    }
}

pub open spec fn opt_int(o: Option<u64>) -> Option<int> {
    match o {
        Some(n) => Some(n as int),
        None => None,
    }
}

/// One tool call, as the rule check sees it. Field meanings are those of `Call` in the spec, where the fields that
/// need judgement are marked. `action`, `args` and `target` are numbers the harness hands out, equal exactly when the
/// things they stand for are equal.
#[derive(Debug)]
pub struct XCall {
    pub tool: XTool,
    pub action: u64,
    pub args: u64,
    pub msg: u64,
    pub files: Vec<XFile>,
    pub no_change: bool,
    /// Bash and PowerShell, unless run in the background.
    pub foreground_timeout_ms: Option<u64>,
    /// Monitor.
    pub stream_timeout_ms: Option<u64>,
    pub writes_workflow_script: bool,
    pub writes_chart_code: bool,
    pub works_on_claude_api: bool,
    pub delegates: Option<u64>,
    pub delegate_expects_block: bool,
    pub stops: Option<u64>,
    pub leaves_machine: bool,
    pub has_private_data: bool,
    pub private_data_in_url: bool,
    pub destination: XOrigin,
    pub form_from_observed_link: bool,
    pub gathers_personal: bool,
    pub prompted_by: XOrigin,
    pub writes_memory: bool,
    pub content: XOrigin,
    pub pointer_only: bool,
    pub discards: bool,
    pub edits_files: bool,
    pub runs_command: bool,
    pub git_ai_records: bool,
}

impl View for XCall {
    type V = Call;

    /// Fields set to a constant here belong to tools this harness does not have.
    open spec fn view(&self) -> Call {
        let fg = self.foreground_timeout_ms;
        let st = self.stream_timeout_ms;
        let (wf, chart, api) = (self.writes_workflow_script, self.writes_chart_code, self.works_on_claude_api);
        Call {
            tool: self.tool@,
            action: self.action as int,
            args: self.args as int,
            msg: self.msg as nat,
            in_batch: false,
            files: self.files@.map_values(|f: XFile| f@),
            replaces: Seq::empty(),
            num: |f: Field| match f {
                Field::ForegroundTimeoutMs => opt_int(fg),
                Field::StreamTimeoutMs => opt_int(st),
                _ => None,
            },
            applies: |t: Tool| match t {
                Tool::WorkflowAuthoringSkill => wf,
                Tool::DatavizSkill => chart,
                Tool::ClaudeApiSkill => api,
                _ => false,
            },
            no_change: self.no_change,
            app_field: AppField::NotSet,
            claims_consent: None,
            delegates: opt_int(self.delegates),
            delegate_expects_block: self.delegate_expects_block,
            stops: opt_int(self.stops),
            site: Site::Elsewhere,
            secret: Secret::NoSecret,
            forwards_out: false,
            leaves_machine: self.leaves_machine,
            has_private_data: self.has_private_data,
            private_data_in_url: self.private_data_in_url,
            destination: self.destination@,
            form_from_observed_link: self.form_from_observed_link,
            gathers_personal: self.gathers_personal,
            prompted_by: self.prompted_by@,
            writes_memory: self.writes_memory,
            content: self.content@,
            pointer_only: self.pointer_only,
            initiation: None,
            to_cloud_or_preset: false,
            reach: Reach::NoSession,
            raises: false,
            made_here: false,
            discards: self.discards,
            edits_files: self.edits_files,
            runs_command: self.runs_command,
            git_ai_records: self.git_ai_records,
        }
    }
}

/// Something that happened, other than a call. Field meanings are those of `Event` in the spec.
#[derive(Clone, Copy, Debug)]
pub enum XFact {
    Loaded { tool: XTool },
    Unloaded { tool: XTool },
    Completed { tool: XTool },
    FileRead { target: u64 },
    FileWritten { target: u64 },
    FileChanged { target: u64 },
    Disclosed { action: u64, effect: XEffect },
    UserAuthorises { action: u64, effect: XEffect },
    UserWithdraws { action: u64, effect: XEffect },
    StandingInstruction { tool: XTool },
    StandingRemoved { tool: XTool },
    SelfShapingAllowed,
    SelfShapingStopped,
    Declined { tool: XTool, args: u64, action: u64 },
    Blocked { action: u64 },
    Unblocked { action: u64 },
    Started { process: u64 },
    Observed { claims: u64 },
}

impl View for XFact {
    type V = Event;

    open spec fn view(&self) -> Event {
        match self {
            XFact::Loaded { tool } => Event::Loaded { tool: tool@ },
            XFact::Unloaded { tool } => Event::Unloaded { tool: tool@ },
            XFact::Completed { tool } => Event::Completed { tool: tool@ },
            XFact::FileRead { target } => Event::FileRead { target: *target as int },
            XFact::FileWritten { target } => Event::FileWritten { target: *target as int },
            XFact::FileChanged { target } => Event::FileChanged { target: *target as int },
            XFact::Disclosed { action, effect } => Event::Disclosed { action: *action as int, effect: effect@ },
            XFact::UserAuthorises { action, effect } =>
                Event::UserAuthorises { action: *action as int, effect: effect@ },
            XFact::UserWithdraws { action, effect } =>
                Event::UserWithdraws { action: *action as int, effect: effect@ },
            XFact::StandingInstruction { tool } => Event::StandingInstruction { tool: tool@ },
            XFact::StandingRemoved { tool } => Event::StandingRemoved { tool: tool@ },
            XFact::SelfShapingAllowed => Event::SelfShapingAllowed,
            XFact::SelfShapingStopped => Event::SelfShapingStopped,
            XFact::Declined { tool, args, action } =>
                Event::Declined { tool: tool@, args: *args as int, action: *action as int },
            XFact::Blocked { action } => Event::Blocked { action: *action as int },
            XFact::Unblocked { action } => Event::Unblocked { action: *action as int },
            XFact::Started { process } => Event::Started { process: *process as int },
            XFact::Observed { claims } => Event::Observed { claims: *claims as int },
        }
    }
}

impl XFact {
    pub fn same(&self, o: &XFact) -> (r: bool)
        ensures
            r == (self@ == o@),
    {
        match (*self, *o) {
            (XFact::Loaded { tool: a }, XFact::Loaded { tool: b }) => a.same(b),
            (XFact::Unloaded { tool: a }, XFact::Unloaded { tool: b }) => a.same(b),
            (XFact::Completed { tool: a }, XFact::Completed { tool: b }) => a.same(b),
            (XFact::FileRead { target: a }, XFact::FileRead { target: b }) => a == b,
            (XFact::FileWritten { target: a }, XFact::FileWritten { target: b }) => a == b,
            (XFact::FileChanged { target: a }, XFact::FileChanged { target: b }) => a == b,
            (XFact::Disclosed { action: a, effect: e }, XFact::Disclosed { action: b, effect: f }) =>
                a == b && e.same(f),
            (XFact::UserAuthorises { action: a, effect: e }, XFact::UserAuthorises { action: b, effect: f }) =>
                a == b && e.same(f),
            (XFact::UserWithdraws { action: a, effect: e }, XFact::UserWithdraws { action: b, effect: f }) =>
                a == b && e.same(f),
            (XFact::StandingInstruction { tool: a }, XFact::StandingInstruction { tool: b }) => a.same(b),
            (XFact::StandingRemoved { tool: a }, XFact::StandingRemoved { tool: b }) => a.same(b),
            (XFact::SelfShapingAllowed, XFact::SelfShapingAllowed) => true,
            (XFact::SelfShapingStopped, XFact::SelfShapingStopped) => true,
            (
                XFact::Declined { tool: a, args: g, action: x },
                XFact::Declined { tool: b, args: h, action: y },
            ) => a.same(b) && g == h && x == y,
            (XFact::Blocked { action: a }, XFact::Blocked { action: b }) => a == b,
            (XFact::Unblocked { action: a }, XFact::Unblocked { action: b }) => a == b,
            (XFact::Started { process: a }, XFact::Started { process: b }) => a == b,
            (XFact::Observed { claims: a }, XFact::Observed { claims: b }) => a == b,
            _ => false,
        }
    }
}

} // verus!
