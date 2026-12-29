// Generated from server HTTP types; do not edit by hand.
// Run npm run contracts:generate to update.

// prettier-ignore
export type AgentUsage = { input: number, output: number, microusd: number, };

// prettier-ignore
export type AgentFailure = "budget" | "context_limit" | "source_unavailable" | "payload_unavailable" | "reservation_unconfirmed" | "unconfirmed_charge" | "settlement_unconfirmed" | "worker" | "queue_timeout" | "access_changed" | "command_unknown";

// prettier-ignore
export type AgentLimits = { input_tokens: number, output_tokens: number, spend_microusd: number, organization_spend_microusd: number | null, organization_actor_spend_microusd: number | null, tool_calls: number, prompt_bytes: number, page_bytes: number, queued_seconds: number, session_minutes: number, command_seconds: number | null, };

// prettier-ignore
export type AgentProfileView = { id: string, model: string, destination: string, retention: string, tools: Array<string>, model_execution: boolean, limits: AgentLimits, };

// prettier-ignore
export type AgentProfileSelection = { revision: string | null, catalog: string, profiles: Array<AgentProfileView>, selected: Array<string>, };

// prettier-ignore
export type AgentCapabilities = { profiles: Array<AgentProfileView>, source_preview: boolean, model_execution: boolean, disabled_reason: string | null, };

// prettier-ignore
export type AgentIssue = { number: number, version: number, title: string, body: string, truncated: boolean, };

// prettier-ignore
export type AgentSource = { develop: boolean, branch: string, commit: string, issue: number | null, issue_version: number | null, };

// prettier-ignore
export type AgentSessionView = { session_id: string, profile: string, model_execution: boolean, title: string, status: string, revision: number, last_seq: number, resumable: boolean, usage: AgentUsage, tool_calls: number, remaining_turns: number, source: AgentSource, updated_ms: number, expires_ms: number, };

// prettier-ignore
export type AgentCitation = { label: string, url: string, };

// prettier-ignore
export type AgentEvent = { "type": "user", seq: number, request_id: string, text: string, } | { "type": "reserved", seq: number, maximum: AgentUsage, } | { "type": "assistant", seq: number, text: string, usage: AgentUsage, } | { "type": "answer_context", seq: number, text: string, } | { "type": "file_context", seq: number, source: AgentCitation, text: string, truncated: boolean, } | { "type": "tool_call", seq: number, tool: string, usage: AgentUsage, } | { "type": "command_call", seq: number, revision: number, command: string, usage: AgentUsage, } | { "type": "command_result", seq: number, revision: number, exit: number | null, output: string | null, timeout: boolean, truncated: boolean, omitted: string | null, outputs: Array<string>, } | { "type": "workspace", seq: number, revision: number, file_count: number, edited: Array<string>, imported: Array<string>, } | { "type": "workspace_read", seq: number, revision: number, path: string, version: string, text: string | null, offset: number | null, next: number | null, } | { "type": "file_list", seq: number, revision: number, directory: string, files: Array<string>, truncated: boolean, } | { "type": "tool_result", seq: number, sources: Array<AgentCitation>, omitted: string | null, truncated: boolean, } | { "type": "waiting", seq: number, question: string, choices: Array<string>, } | { "type": "answered", seq: number, request_id: string, text: string, } | { "type": "resumed", seq: number, request_id: string, } | { "type": "completed", seq: number, } | { "type": "interrupted", seq: number, reason: AgentFailure, };

// prettier-ignore
export type AgentProposal = { revision: number, message: string, title: string, body: string, };

// prettier-ignore
export type AgentText = string | { bytes: number, zlib: string, };

// prettier-ignore
export type AgentFile = { path: string, expected_blob: string | null, mode: number, before: AgentText | null, after: AgentText | null, };

// prettier-ignore
export type AgentChanges = { revision: number, workspace_revision: number, browser_preview: boolean, digest: string, branch: string, branch_exists: boolean, current_head: string | null, file_count: number, files: Array<AgentFile>, partial_file: AgentFile | null, proposal: AgentProposal | null, request_id: string | null, commit: string | null, pull: number | null, };

// prettier-ignore
export type AgentPreviewFrame = { step: number, expires_ms: number, jpeg: string | null, };

// prettier-ignore
export type CredentialRequestState = "absent" | "pending" | "active" | "revoked" | "cancelled";

// prettier-ignore
export type AccountCredentialRequestStatus = { request_id: string, credential_id: string, state: CredentialRequestState, };

// prettier-ignore
export type PersonalTokenScope = "repo" | "read:org" | "delete_repo" | "workflow" | "gist";

// prettier-ignore
export type PersonalTokenCreateRequest = { name: string, scopes: Array<string>, expires_in_days: number | null, request_id: string, expected_sign_in_id: string, };

// prettier-ignore
export type PersonalTokenSummary = { id: string, name: string, scopes: Array<PersonalTokenScope>, created_at: number, expires_at: number, expired: boolean, };

// prettier-ignore
export type CreatedPersonalToken = { token: string, id: string, name: string, scopes: Array<PersonalTokenScope>, created_at: number, expires_at: number, expired: boolean, };

// prettier-ignore
export type PersonalTokenCreation = { "state": "issued", credential: CreatedPersonalToken, } | { "state": "existing", request: AccountCredentialRequestStatus, };

// prettier-ignore
export type PersonalTokenInventory = { "state": "missing" } | { "state": "ready", items: Array<PersonalTokenSummary>, pending: Array<PersonalTokenSummary>, };

// prettier-ignore
export type S3KeyScope = "read" | "write";

// prettier-ignore
export type S3KeyCreateRequest = { name: string, scope: S3KeyScope, expires_in_days: number | null, request_id: string, expected_sign_in_id: string, };

// prettier-ignore
export type S3KeySummary = { access_key_id: string, name: string, scope: S3KeyScope, created_at: number, expires_at: number, expired: boolean, };

// prettier-ignore
export type CreatedS3Key = { secret_access_key: string, access_key_id: string, name: string, scope: S3KeyScope, created_at: number, expires_at: number, expired: boolean, };

// prettier-ignore
export type S3KeyCreation = { "state": "issued", credential: CreatedS3Key, } | { "state": "existing", request: AccountCredentialRequestStatus, };

// prettier-ignore
export type S3KeyInventory = { "state": "missing", enabled: boolean, } | { "state": "ready", enabled: boolean, endpoint: string | null, region: string, keys: Array<S3KeySummary>, pending: Array<S3KeySummary>, };

// prettier-ignore
export type SessionIdentity = { issuer: string, subject: string, name: string, };

// prettier-ignore
export type SessionMode = "local" | "oidc" | "github";

// prettier-ignore
export type Session = { sign_in_id: string | null, authenticated: boolean, mode: SessionMode, user: SessionIdentity | null, csrf: string | null, can_sign_up: boolean, avatar?: AvatarConfig, };

// prettier-ignore
export type IcebergRule = { reference: string, namespace: string, table: string, column: string, min_rows: number, max_null_percent: number, unique: boolean, hours: number, };

// prettier-ignore
export type IcebergPolicy = { owner: string, classification: string, share_results: boolean, admin_sql_only: boolean, rule: IcebergRule | null, };

// prettier-ignore
export type IcebergCheck = { revision: string, commit: string | null, checked_ms: number, rows: string | null, nulls: string | null, duplicates: string | null, alerts: Array<string>, };

// prettier-ignore
export type IcebergPolicyEvent = { revision: string, at_ms: number, actor: string, policy: IcebergPolicy, };

// prettier-ignore
export type IcebergControls = { revision: string, policy: IcebergPolicy, next_ms: number | null, running_until_ms: number | null, history: Array<IcebergCheck>, audit: Array<IcebergPolicyEvent>, };

// prettier-ignore
export type IcebergOptimization = { buckets: [number, number, number, number, number], inputs: number, outputs: number, rewrite_bytes: number, };

// prettier-ignore
export type IcebergCompute = { revision: string, subjects: Array<string>, weights: { [key in string]: number }, };

// prettier-ignore
export type IcebergRunState = "queued" | "running" | "completed" | "failed" | "cancelled" | "interrupted" | "result_too_large" | "result_expired";

// prettier-ignore
export type IcebergRun = { comparison?: string, favorite: boolean, statement?: IcebergQuery, id: string, request_id: string, commit: string | null, started_ms: number, finished_ms: number | null, state: IcebergRunState, background: boolean, statement_hash: string, inputs: string | null, result_bytes: number, };

// prettier-ignore
export type IcebergSource = { alias: string, namespace: Array<string>, table: string, snapshot: string | null, };

// prettier-ignore
export type IcebergQuery = { request_id: string, rev: string, inputs: Array<IcebergSource>, sql: string, };

// prettier-ignore
export type IcebergScan = { manifests: number, selected_manifests: number, manifest_bytes: number, manifest_version_hits: number, prefetched_groups: number, peak_window_bytes: number, runtime_filter: boolean, remote_groups: number, remote_tasks: number, remote_reducers: number, reused_tasks: number, exchange_bytes: number, checkpoint_bytes: number, remote_bytes: number, task_replays: number, files: number, selected_files: number, groups: number, selected_groups: number, selected_rows: number, peak_group_bytes: number, read_bytes: number, reads: number, };

// prettier-ignore
export type IcebergQueryInput = { alias: string, uuid: string, schema: number, snapshot: string | null, scan: IcebergScan, };

// prettier-ignore
export type IcebergConnection = { warehouse: string, reference: string, s3_endpoint: string | null, region: string, };

// prettier-ignore
export type IcebergSnapshot = { id: string, operation: string, totals: { [key in string]: string }, timestamp_ms: number, };

// prettier-ignore
export type IcebergTableView = { uuid: string, alerts: number, sql_restricted: boolean, name: string, location: string, format_version: number, schema_id: number, schema: unknown, current_snapshot: string | null, snapshot_count: number, snapshots: Array<IcebergSnapshot>, snapshot_context: Array<IcebergSnapshot>, };

// prettier-ignore
export type IcebergBrowserView = { can_compute: boolean, connection: IcebergConnection | null, commit: string | null, namespaces: Array<string>, tables: Array<string>, next_cursor: string | null, table: IcebergTableView | null, };

// prettier-ignore
export type IcebergRetention = { min_snapshots: number, max_snapshot_age_hours: number, };

// prettier-ignore
export type IcebergRewrite = { snapshot: string, input_bytes: number, output_bytes: number, outputs: number, };

// prettier-ignore
export type IcebergMaintenanceResult = { id: string, started_ms: number, finished_ms: number, reference: string, expired_snapshots: number | null, compacted_files: number | null, rewrite: IcebergRewrite | null, error: string | null, };

// prettier-ignore
export type IcebergMaintenanceView = { retention: IcebergRetention | null, compact: boolean, reference: string | null, due_ms: number | null, running_since_ms: number | null, recovering: boolean, cleanup_due_ms: number | null, last_cleanup_ms: number | null, history: Array<IcebergMaintenanceResult>, };

// prettier-ignore
export type IcebergOperations = { observed_ms: number, maintenance: IcebergMaintenanceView, pending_compactions: number, append_turns: number, running_queries: number, queued_queries: number, awaiting_recovery: number, reserved_bytes: number, result_limit: number, retired_requests: number, monitors: number, unchecked: number, failing: number, };

// prettier-ignore
export type DatasetJobOperation = "prepare" | "prepare_search";

// prettier-ignore
export type SearchSpec = { field: string, dimension: number, metric: string, model: string, revision: string, columns: Array<string>, };

// prettier-ignore
export type DatasetJobRequest = { operation: DatasetJobOperation, search?: SearchSpec, rev: string, config: string, split: string, request_id: string, };

// prettier-ignore
export type DatasetJobState = "queued" | "running" | "retrying" | "ready" | "failed" | "cancelled";

// prettier-ignore
export type DatasetJobProgress = { completed_shards: number, total_shards: number, };

// prettier-ignore
export type DatasetJob = { id: string, commit: string, config: string, split: string, state: DatasetJobState, attempt: number, progress: DatasetJobProgress | null, retry_after_ms: number | null, message: string | null, };

// prettier-ignore
export type MergeQueueState = "waiting" | "preparing" | "candidate_scheduled" | "publishing";

// prettier-ignore
export type MergeQueueItem = { pull: number, title: string, request_id: string, head_oid: string, state: MergeQueueState, can_remove: boolean, can_prioritize: boolean, };

// prettier-ignore
export type MergeQueuePage = { items: Array<MergeQueueItem>, next: string | null, };

// prettier-ignore
export type BranchProtection = { branch: string, required_approvals: number, required_code_owner_reviews?: boolean, require_last_push_approval?: boolean, require_conversation_resolution?: boolean, require_up_to_date?: boolean, require_merge_queue?: boolean, require_linear_history?: boolean, allow_deletions?: boolean, required_checks: Array<string>, required_integrations?: Array<string>, required_workflows?: Array<string>, };

// prettier-ignore
export type FilePreviewState = { "state": "inline", text: string, } | { "state": "omitted_size" } | { "state": "binary" } | { "state": "unsupported_encoding" };

// prettier-ignore
export type FilePreview = { oid: string, size: number, stored_size?: number, mode: string, classification: string, commit: string, generation: number, preview: FilePreviewState, };

// prettier-ignore
export type RepositoryAccess = "read" | "triage" | "moderate" | "write" | "maintain" | "admin";

// prettier-ignore
export type RepositoryMember = { subject: string, name: string, access: RepositoryAccess, };

// prettier-ignore
export type RepositoryGroup = { group: string, access: RepositoryAccess, };

// prettier-ignore
export type AccessUpdate = { expected_revision: number, members: Array<RepositoryMember>, groups: Array<RepositoryGroup>, };

// prettier-ignore
export type MembershipState = { revision: number, members: Array<RepositoryMember>, groups: Array<RepositoryGroup>, can_admin: boolean, groups_supported: boolean, };

// prettier-ignore
export type TeamGrant = { team: string, access: RepositoryAccess, };

// prettier-ignore
export type OrganizationAccess = { id: string, teams: Array<TeamGrant>, };

// prettier-ignore
export type TeamAccessState = { revision: number, organization: OrganizationAccess, team_names: { [key in string]: string }, };

// prettier-ignore
export type TeamAccessUpdate = { expected_revision: number, teams: Array<TeamGrant>, };

// prettier-ignore
export type RepositoryAssignee = { id: string, name: string, profile: ActorSummary | null, };

// prettier-ignore
export type AvatarVariant = "beam" | "marble" | "pixel" | "sunset" | "ring" | "bauhaus" | "geometric" | "abstract";

// prettier-ignore
export type AvatarConfig = { variant: AvatarVariant, seed: string, colors: Array<string>, };

// prettier-ignore
export type ActorProfile = { id: string, handle: string, name: string, version: number, created_at_ms: number, updated_at_ms: number, avatar?: AvatarConfig, };

// prettier-ignore
export type ActorSummary = { id: string, handle: string, name: string, avatar?: AvatarConfig, };

// prettier-ignore
export type OwnProfile = { profile: ActorProfile | null, avatar?: AvatarConfig, suggested_handle?: string, };

// prettier-ignore
export type AvatarResponse = { avatar: AvatarConfig | null, };

// prettier-ignore
export type ReviewAvailability = { version: number, busy: boolean, expires_at_ms: number | null, };

// prettier-ignore
export type ReviewAvailabilityChoice = "available" | "thirty_minutes" | "one_hour" | "four_hours" | "one_day" | "one_week" | "until_cleared";

// prettier-ignore
export type OrganizationRole = "member" | "owner";

// prettier-ignore
export type Organization = { id: string, handle: string, name: string, description: string, website?: string, email?: string, location?: string, avatar?: AvatarConfig, version: number, created_at_ms: number, updated_at_ms: number, };

// prettier-ignore
export type InvitationState = "pending" | "accepted" | "declined" | "cancelled" | "expired";

// prettier-ignore
export type Invitation = { recipient: string, role: OrganizationRole, version: number, member_version: number, state: InvitationState, created_at_ms: number, expires_at_ms: number, reinstates?: boolean, };

// prettier-ignore
export type Reinstatement = { version: number, role: OrganizationRole, };

// prettier-ignore
export type InvitationView = { organization: Organization | null, invitation: Invitation | null, reinstatement?: Reinstatement, };

// prettier-ignore
export type OrganizationView = { organization: Organization, actor: string, role: OrganizationRole, can_create: boolean, package_registries: boolean, };

// prettier-ignore
export type OrganizationPage<T> = { items: Array<T>, next: string | null, revision: number, };

// prettier-ignore
export type OrganizationMembership = { actor: string, role: OrganizationRole, version: number, profile: ActorSummary | null, };

// prettier-ignore
export type OrganizationMembers = { can_manage: boolean, items: Array<OrganizationMembership>, next: string | null, revision: number, };

// prettier-ignore
export type OutsideCollaborator = { key: string, name: string, profile: ActorSummary | null, repository_count: number, };

// prettier-ignore
export type OutsideCollaboratorRepository = { id: string, owner: string, name: string, access: RepositoryAccess, };

// prettier-ignore
export type IssueTypeColor = "gray" | "blue" | "green" | "yellow" | "orange" | "red" | "purple" | "pink";

// prettier-ignore
export type IssueType = { id: string, name: string, description: string, color: IssueTypeColor, enabled: boolean, };

// prettier-ignore
export type IssueTypeSchema = { version: number, definitions: Array<IssueType>, };

// prettier-ignore
export type ProjectAccessRole = "none" | "read" | "write" | "admin";

// prettier-ignore
export type OrganizationProjectWorkspace = { name: string, can_create: boolean, };

// prettier-ignore
export type OrganizationProjectPolicy = { version: number, role: ProjectAccessRole, affected_projects: number, scope: string, };

// prettier-ignore
export type AuditAction = "organization_created" | "tenant_bound" | "automation_changed" | "organization_edited" | "organization_membership" | "organization_invitation" | "rulesets_changed" | "repository_properties_changed" | "issue_types_changed" | "project_changed" | "team_created" | "team_edited" | "team_group_sync" | "team_deleted" | "team_membership" | "team_creation_policy" | "repository_policy_changed" | "project_policy_changed" | "repository_registered" | "repository_access_changed" | "repository_transferred_in" | "repository_transferred_out" | "repository_deleted" | "repository_restored" | "repository_visibility_changed" | "outside_collaborators_removed" | "collaborator_grants_retained";

// prettier-ignore
export type AuditRepository = { id: string, name: string, };

// prettier-ignore
export type AuditEvent = { id: string, occurred_at_ms: number, action: AuditAction, actor: string | null, actor_profile: ActorSummary | null, operator: boolean, account: string | null, team: string | null, project: string | null, repository: AuditRepository | null, detail: string | null, };

// prettier-ignore
export type AuditPage = { items: Array<AuditEvent>, next: string | null, };

// prettier-ignore
export type AutomationAccess = "read" | "write";

// prettier-ignore
export type AutomationToken = { id: string, expires_at: number, };

// prettier-ignore
export type AutomationGrant = { repository: string, name: string | null, access: AutomationAccess, current: boolean, };

// prettier-ignore
export type AutomationIdentity = { id: string, name: string, enabled: boolean, grants: Array<AutomationGrant>, tokens: Array<AutomationToken>, };

// prettier-ignore
export type AutomationSnapshot = { version: number, identities: Array<AutomationIdentity>, };

// prettier-ignore
export type MemberAccessAccount = "active" | "suspended" | "provider_unavailable";

// prettier-ignore
export type MemberAccessTeam = { id: string, name: string, access: RepositoryAccess, };

// prettier-ignore
export type AccessRepository = { id: string, owner: string, name: string, access: RepositoryAccess | null, direct: RepositoryAccess | null, fork_creator: RepositoryAccess | null, teams: Array<MemberAccessTeam>, organization_owner: boolean, baseline: RepositoryAccess | null, sso_group_ceiling: RepositoryAccess | null, inherited_from: string | null, };

// prettier-ignore
export type MemberRepositoryAccess = { account: MemberAccessAccount, managed: boolean, items: Array<AccessRepository>, next: string | null, };

// prettier-ignore
export type OutsideRemovalImpact = { collaborators: number, repositories: number, grants: number, };

// prettier-ignore
export type OutsideRemovalPlan = { organization_revision: number, catalog_revision: number, collaborators: Array<string>, confirmation: string, };

// prettier-ignore
export type OutsideRemovalPreview = { plan: OutsideRemovalPlan, impact: OutsideRemovalImpact, repository_names: Array<string>, };

// prettier-ignore
export type InvitationOffer = { invitation: Invitation, profile: ActorSummary | null, };

// prettier-ignore
export type TeamVisibility = "closed" | "secret";

// prettier-ignore
export type TeamRole = "member" | "maintainer";

// prettier-ignore
export type Team = { id: string, name: string, description: string, visibility: TeamVisibility, parent?: string, version: number, created_at_ms: number, updated_at_ms: number, };

// prettier-ignore
export type TeamView = { team: Team, role: TeamRole | null, can_manage: boolean, ancestors?: Array<string>, tree_version?: number, };

// prettier-ignore
export type TeamSummary = { members: number, team: Team, role: TeamRole | null, can_manage: boolean, ancestors?: Array<string>, tree_version?: number, };

// prettier-ignore
export type TeamMembership = { actor: string, role: TeamRole | null, version: number, };

// prettier-ignore
export type TeamPolicy = { member_creation: boolean, version: number, };

// prettier-ignore
export type ReviewRoutingAlgorithm = "disabled" | "round_robin" | "fewest_open";

// prettier-ignore
export type ReviewRoutingOptions = { count_existing: boolean, keep_team: boolean, };

// prettier-ignore
export type ReviewRoutingSettings = { version: number, algorithm: ReviewRoutingAlgorithm, reviewers: number, excluded: Array<string>, options: ReviewRoutingOptions, };

// prettier-ignore
export type TeamHierarchySide = "child" | "parent";

// prettier-ignore
export type TeamHierarchyDecision = "approve" | "decline" | "withdraw";

// prettier-ignore
export type TeamHierarchyRequest = { id: string, child: string, child_name: string, parent: string, parent_name: string, side: TeamHierarchySide, can_review: boolean, can_approve: boolean, can_withdraw: boolean, };

// prettier-ignore
export type TeamHierarchyRequests = { items: Array<TeamHierarchyRequest>, next: string | null, organization_name?: string, };

// prettier-ignore
export type TeamRequestInboxItem = { organization: string, organization_name: string, request: TeamHierarchyRequest, };

// prettier-ignore
export type TeamRequestInboxPage = { items: Array<TeamRequestInboxItem>, next: string | null, };

// prettier-ignore
export type TeamCommand = { "kind": "create", name: string, description: string, visibility: TeamVisibility, parent?: string, } | { "kind": "edit", team: string, version: number, name: string, description: string, visibility: TeamVisibility, } | { "kind": "delete", team: string, version: number, hierarchy_version?: number, } | { "kind": "reparent", team: string, version: number, parent: string | null, } | { "kind": "propose_hierarchy", team: string, parent: string, version: number, side: TeamHierarchySide, } | { "kind": "decide_hierarchy", team: string, request: string, decision: TeamHierarchyDecision, } | { "kind": "member", team: string, member: string, version: number, role: TeamRole | null, } | { "kind": "review_routing", team: string, version: number, algorithm: ReviewRoutingAlgorithm, reviewers: number, excluded?: Array<string>, options?: ReviewRoutingOptions, } | { "kind": "policy", version: number, member_creation: boolean, };

// prettier-ignore
export type TeamSubmission = { request_id: string, command: TeamCommand, };

// prettier-ignore
export type TeamAcknowledgement = { "outcome": "applied", id: string, } | { "outcome": "cancelled", id: string, };

// prettier-ignore
export type TeamListing = { can_create: boolean, items: Array<TeamSummary>, next: string | null, revision: number, };

// prettier-ignore
export type TeamMember = { actor: string, role: TeamRole | null, version: number, profile: ActorSummary | null, inherited?: boolean, };

// prettier-ignore
export type TeamRoster = { can_manage: boolean, items: Array<TeamMember>, next: string | null, revision: number, };

// prettier-ignore
export type OrganizationEnrollment = "existing_members" | "enroll_members";

// prettier-ignore
export type TeamIdentityGroupChange = { "kind": "link", group: string, enrollment: OrganizationEnrollment, } | { "kind": "unlink", generation: string, };

// prettier-ignore
export type OrganizationMembershipSource = { generation: string, team: string, group: string, enrollment: OrganizationEnrollment, effective: boolean, };

// prettier-ignore
export type OrganizationMemberSources = { manual: boolean, removed_version: number | null, sources: Array<OrganizationMembershipSource>, revision: number, next: string | null, };

// prettier-ignore
export type TeamIdentityGroup = { id: string, name: string, generation: string, enrollment: OrganizationEnrollment, };

// prettier-ignore
export type TeamIdentityGroupStatus = { group: TeamIdentityGroup | null, version: number, enabled: boolean, can_link: boolean, applied_revision: number | null, applied_at_ms: number | null, diagnostics: TeamProvisioningDiagnostics, };

// prettier-ignore
export type TeamProvisioningFailureCode = "authority_unavailable" | "source_changed" | "preparation_required";

// prettier-ignore
export type TeamProvisioningFailure = { code: TeamProvisioningFailureCode, at: number, };

// prettier-ignore
export type TeamProvisioningTarget = { group: string, generation: string, projection_revision: number, };

// prettier-ignore
export type TeamProvisioningDiagnostics = { "state": "available", desired_group_revision: number | null, desired_projection_revision: number | null, target: TeamProvisioningTarget | null, pending: boolean, failure: TeamProvisioningFailure | null, } | { "state": "unavailable" } | { "state": "preparation_required" } | { "state": "not_authorized" };

// prettier-ignore
export type TeamProvisioningRetryOutcome = { "state": "applied", target: TeamProvisioningTarget, } | { "state": "pending", target: TeamProvisioningTarget, } | { "state": "superseded", target: TeamProvisioningTarget, };

// prettier-ignore
export type TeamIdentityGroupRequest = { request_id: string, version: number, change: TeamIdentityGroupChange, };

// prettier-ignore
export type TeamIdentityGroupOutcome = { "state": "applied" } | { "state": "no_effect" };

// prettier-ignore
export type BillingStatus = "disabled" | "available" | "setup_pending" | "metering_pending" | "active" | "export" | "canceled";

// prettier-ignore
export type BillingPlan = { team_cents: number, storage_cents_per_gib_month: number, download_cents_per_gib: number, included_storage_gib_months: number, included_download_gib: number, export_days: number, };

// prettier-ignore
export type BillingCurrentUsage = { period_start: number, period_end: number, observed_through: number, download_observed_at: number | null, download_gib: string | null, remaining_download_gib: string | null, storage_gib_months: string | null, remaining_storage_gib_months: string | null, estimate_cents: number | null, };

// prettier-ignore
export type BillingUsage = { period_start: number, period_end: number, measured_through: number, storage_gib_months: string, download_gib: string, estimate_cents: number, };

// prettier-ignore
export type BillingInvoice = { period_start: number, period_end: number, status: string, total_cents: number, credited_cents: number, standalone_refund_cents: number, dispute_status: string | null, disputed_cents: number | null, next_payment_at: number | null, payment_issue: string | null, };

// prettier-ignore
export type BillingCloseStatus = "verifying_usage" | "usage_review" | "awaiting_invoice" | "reconciling_invoice";

// prettier-ignore
export type BillingPendingPeriod = { period_start: number, period_end: number, status: BillingCloseStatus, };

// prettier-ignore
export type BillingOverview = { status: BillingStatus, plan: BillingPlan | null, usage: BillingUsage | null, invoices: Array<BillingInvoice>, can_manage_payment: boolean, can_set_up: boolean, collection_paused: boolean, pending_period: BillingPendingPeriod | null, cancellation_at: number | null, export_ends_at: number | null, accepted_plan_revision: number | null, activated_at: number | null, current_usage: BillingCurrentUsage | null, export_download_gib: string | null, };

// prettier-ignore
export type BillingRepositoryUsage = { repository: string, name: string | null, downloaded_gib: string | null, export_download_gib: string | null, native_git_gib: string | null, native_xet_gib: string | null, native_lfs_gib: string | null, storage_observed_at: number | null, };

// prettier-ignore
export type BillingRepositoryUsagePage = { period_start: number, period_end: number, items: Array<BillingRepositoryUsage>, next: string | null, };

// prettier-ignore
export type BillingInvoicePage = { items: Array<BillingInvoice>, next: string | null, };
