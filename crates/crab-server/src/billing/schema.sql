CREATE TABLE crab_billing_accounts (
    organization uuid NOT NULL,
    authorizing_actor uuid NOT NULL,
    setup_attempt uuid NOT NULL,
    created_at bigint NOT NULL,
    plan_revision integer NOT NULL,
    storage_max_bytes bigint CHECK (storage_max_bytes > 0),
    storage_reserved_bytes bigint NOT NULL DEFAULT 0 CHECK (storage_reserved_bytes >= 0),
    stripe_customer text,
    checkout_session text,
    payment_ready boolean NOT NULL DEFAULT false,
    activated_at bigint,
    cancellation_at bigint,
    setup_refresh_after timestamptz NOT NULL DEFAULT now(),
    export_ends_at bigint,
    delivery_frozen_through bigint,
    payment_ready_at timestamptz,
    activation_retry_after timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (organization),
    UNIQUE (checkout_session),
    UNIQUE (setup_attempt),
    UNIQUE (stripe_customer),
    CHECK (activated_at IS NULL OR payment_ready),
    CHECK (plan_revision = 1),
    CONSTRAINT crab_billing_export_window CHECK (cancellation_at IS NULL AND export_ends_at IS NULL OR cancellation_at IS NOT NULL AND export_ends_at IS NOT NULL AND cancellation_at < export_ends_at)
);
CREATE INDEX crab_billing_activation_pending ON crab_billing_accounts (activation_retry_after, organization) WHERE payment_ready AND activated_at IS NULL;

-- One provider root per ledger. Shared Xet keys have one claim per
-- placement, but consume capacity only once within an organization.
CREATE TABLE crab_billing_storage_claims (
    organization uuid NOT NULL REFERENCES crab_billing_accounts(organization),
    repository uuid NOT NULL,
    placement_generation bigint NOT NULL,
    object_key text NOT NULL,
    encoded_bytes bigint NOT NULL CHECK (encoded_bytes >= 0),
    sweep_digest text CHECK (sweep_digest ~ '^[0-9a-f]{64}$'),
    PRIMARY KEY (organization, object_key, repository, placement_generation)
);
CREATE INDEX crab_billing_storage_placement ON crab_billing_storage_claims (repository, placement_generation, organization);

CREATE INDEX crab_billing_pending_storage_sweep ON crab_billing_storage_claims
    (repository, placement_generation, sweep_digest, object_key) WHERE sweep_digest IS NOT NULL;

CREATE TABLE crab_billing_periods (
    organization uuid NOT NULL,
    period_start bigint NOT NULL,
    period_end bigint NOT NULL,
    active_start bigint NOT NULL,
    active_end bigint NOT NULL,
    stored_byte_seconds numeric(38,0) NOT NULL,
    downloaded_bytes bigint NOT NULL,
    measured_through bigint NOT NULL,
    coverage_digest text,
    collection_retry_after timestamptz NOT NULL DEFAULT now(),
    invoice_refresh_after timestamptz NOT NULL DEFAULT now(),
    stripe_invoice text,
    invoice_status text,
    invoice_total_cents bigint,
    next_payment_at bigint,
    payment_issue text,
    payment_issue_at bigint NOT NULL DEFAULT 0,
    PRIMARY KEY (organization, period_start),
    UNIQUE (stripe_invoice),
    FOREIGN KEY (organization) REFERENCES crab_billing_accounts(organization),
    CONSTRAINT crab_billing_coverage_digest CHECK (coverage_digest IS NULL OR coverage_digest ~ '^[0-9a-f]{64}$'),
    CHECK (period_start < period_end),
    CHECK (period_start <= active_start AND active_start <= active_end AND active_end <= period_end),
    CHECK (period_start <= measured_through AND measured_through <= period_end),
    CHECK (coverage_digest IS NULL OR measured_through = period_end),
    CHECK (downloaded_bytes >= 0),
    CHECK (payment_issue = ANY (ARRAY['failed', 'action_required'])),
    CHECK (stored_byte_seconds >= 0::numeric)
);
CREATE INDEX crab_billing_unissued_periods ON crab_billing_periods (organization, period_start) WHERE invoice_status IS NULL;

CREATE TABLE crab_billing_webhooks (
    event text NOT NULL,
    kind text NOT NULL,
    stripe_object text NOT NULL,
    processed boolean NOT NULL DEFAULT false,
    retry_after timestamptz NOT NULL DEFAULT now(),
    event_created_at bigint NOT NULL DEFAULT 0,
    received_at timestamptz NOT NULL DEFAULT statement_timestamp(),
    PRIMARY KEY (event)
);
CREATE INDEX crab_billing_pending_webhook_age ON crab_billing_webhooks (received_at) WHERE NOT processed;

CREATE TABLE crab_billing_deliveries (
    attempt uuid NOT NULL,
    organization uuid NOT NULL,
    repository uuid NOT NULL,
    ownership_epoch bigint NOT NULL,
    period_start bigint NOT NULL,
    confirmed_bytes bigint NOT NULL DEFAULT 0,
    terminal boolean NOT NULL DEFAULT false,
    repository_name text,
    checkpointed_at timestamptz NOT NULL DEFAULT now(),
    incomplete boolean NOT NULL DEFAULT false,
    admitted_at bigint NOT NULL DEFAULT floor(EXTRACT(epoch FROM clock_timestamp()))::bigint,
    export boolean NOT NULL DEFAULT false,
    placement_generation bigint,
    meter_revision integer,
    surface text,
    waiver_digest text,
    waived_at timestamptz,
    PRIMARY KEY (attempt),
    FOREIGN KEY (organization) REFERENCES crab_billing_accounts(organization),
    CHECK ((meter_revision IS NULL) = (placement_generation IS NULL) AND (meter_revision IS NULL) = (surface IS NULL)),
    CHECK ((waiver_digest IS NULL) = (waived_at IS NULL) AND (waiver_digest IS NULL OR terminal AND NOT export AND waived_at >= checkpointed_at)),
    CHECK (confirmed_bytes >= 0),
    CHECK (meter_revision > 0),
    CHECK (placement_generation > 0),
    CHECK (surface = ANY (ARRAY['git', 'lfs', 'browser', 'catalog_s3'])),
    CHECK (waiver_digest ~ '^[0-9a-f]{64}$'),
    CONSTRAINT crab_billing_delivery_state CHECK (NOT (terminal AND incomplete))
);
CREATE INDEX crab_billing_delivery_history ON crab_billing_deliveries (organization, period_start, repository, attempt DESC);
CREATE INDEX crab_billing_delivery_recovery ON crab_billing_deliveries (checkpointed_at, attempt) WHERE NOT terminal AND NOT incomplete;
CREATE INDEX crab_billing_delivery_coverage_attempts ON crab_billing_deliveries (organization, period_start, attempt) WHERE NOT export;
CREATE INDEX crab_billing_incomplete_delivery_age ON crab_billing_deliveries (checkpointed_at) WHERE incomplete AND NOT export;

CREATE TABLE crab_billing_native_storage (
    organization uuid NOT NULL,
    repository uuid NOT NULL,
    repository_name text NOT NULL,
    ownership_epoch bigint NOT NULL,
    placement_generation bigint NOT NULL,
    state_digest text NOT NULL,
    observed_at bigint NOT NULL,
    git_bytes bigint NOT NULL,
    xet_bytes bigint NOT NULL,
    lfs_bytes bigint NOT NULL,
    period_start bigint NOT NULL,
    CONSTRAINT crab_billing_native_storage_pkey PRIMARY KEY (organization, period_start, repository, ownership_epoch, placement_generation),
    FOREIGN KEY (organization) REFERENCES crab_billing_accounts(organization),
    CHECK (git_bytes >= 0),
    CHECK (lfs_bytes >= 0),
    CHECK (ownership_epoch >= 0),
    CHECK (placement_generation > 0),
    CHECK (state_digest ~ '^[0-9a-f]{64}$'),
    CHECK (xet_bytes >= 0)
);

CREATE TABLE crab_billing_merchant (
    test_mode boolean NOT NULL DEFAULT true,
    stripe_account text NOT NULL,
    collection_paused boolean NOT NULL DEFAULT false,
    PRIMARY KEY (test_mode),
    CHECK (test_mode)
);

CREATE TABLE crab_billing_period_sources (
    organization uuid NOT NULL,
    period_start bigint NOT NULL,
    source text NOT NULL,
    measured_through bigint NOT NULL,
    active_start bigint NOT NULL,
    active_end bigint NOT NULL,
    quantity numeric(38,0) NOT NULL,
    evidence_digest text NOT NULL,
    quarantined_at timestamptz,
    PRIMARY KEY (organization, period_start, source),
    FOREIGN KEY (organization) REFERENCES crab_billing_accounts(organization),
    CHECK (measured_through > period_start),
    CHECK (period_start <= active_start AND active_start < active_end AND active_end <= measured_through),
    CHECK (source <> 'delivery' OR quantity <= '9223372036854775807'::bigint::numeric),
    CHECK (source <> 'retention' OR quantity <= ('9223372036854775807'::bigint::numeric * 2678400::numeric)),
    CHECK ((to_timestamp(measured_through::double precision) AT TIME ZONE 'UTC') = ((to_timestamp(period_start::double precision) AT TIME ZONE 'UTC') + '1 mon'::interval)),
    CHECK (evidence_digest ~ '^[0-9a-f]{64}$'),
    CHECK ((to_timestamp(period_start::double precision) AT TIME ZONE 'UTC') = date_trunc('month', (to_timestamp(period_start::double precision) AT TIME ZONE 'UTC'))),
    CHECK (quantity >= 0::numeric),
    CHECK (source = ANY (ARRAY['retention', 'delivery']))
);

CREATE TABLE crab_billing_git_publications (
    organization uuid NOT NULL,
    repository uuid NOT NULL,
    ownership_epoch bigint NOT NULL,
    placement_generation bigint NOT NULL,
    sequence bigint NOT NULL,
    acknowledged_at_ms bigint NOT NULL,
    base_root text NOT NULL,
    transaction_id text NOT NULL,
    run_hash text NOT NULL,
    run_size bigint NOT NULL,
    PRIMARY KEY (repository, sequence),
    FOREIGN KEY (organization) REFERENCES crab_billing_accounts(organization),
    CHECK (acknowledged_at_ms > 0),
    CHECK (base_root ~ '^[0-9a-f]{64}$'),
    CHECK (ownership_epoch >= 0),
    CHECK (placement_generation > 0),
    CHECK (run_hash ~ '^[0-9a-f]{64}$'),
    CHECK (run_size > 0),
    CHECK (sequence > 0),
    CHECK (transaction_id ~ '^[0-9a-f]{64}$')
);

CREATE TABLE crab_billing_retained_objects (
    organization uuid NOT NULL,
    repository uuid NOT NULL,
    ownership_epoch bigint NOT NULL,
    placement uuid NOT NULL,
    object_digest text NOT NULL,
    retained_from bigint NOT NULL,
    retained_until bigint,
    encoded_bytes bigint NOT NULL,
    source_digest text NOT NULL,
    PRIMARY KEY (organization, placement, object_digest, repository, ownership_epoch, retained_from),
    FOREIGN KEY (organization) REFERENCES crab_billing_accounts(organization),
    CHECK (retained_until IS NULL OR retained_until > retained_from),
    CHECK (encoded_bytes >= 0),
    CHECK (object_digest ~ '^[0-9a-f]{64}$'),
    CHECK (ownership_epoch >= 0),
    CHECK (source_digest ~ '^[0-9a-f]{64}$')
);
CREATE INDEX crab_billing_retained_object_window ON crab_billing_retained_objects (organization, retained_from, retained_until);

CREATE TABLE crab_billing_asset_receipts (
    repository uuid NOT NULL,
    sequence bigint NOT NULL,
    digest text NOT NULL,
    receipt jsonb NOT NULL,
    observed_by_ms bigint NOT NULL DEFAULT floor(EXTRACT(epoch FROM statement_timestamp()) * 1000::numeric)::bigint,
    PRIMARY KEY (repository, sequence),
    CHECK (digest ~ '^[0-9a-f]{64}$'),
    CHECK (observed_by_ms > 0),
    CHECK (sequence > 0)
);

CREATE TABLE crab_billing_credit_notes (
    stripe_credit_note text NOT NULL,
    stripe_invoice text NOT NULL,
    amount_cents bigint NOT NULL,
    created_at bigint NOT NULL,
    voided boolean NOT NULL,
    PRIMARY KEY (stripe_credit_note),
    FOREIGN KEY (stripe_invoice) REFERENCES crab_billing_periods(stripe_invoice),
    CHECK (amount_cents > 0),
    CHECK (created_at > 0)
);
CREATE INDEX crab_billing_credit_notes_invoice ON crab_billing_credit_notes (stripe_invoice);

CREATE TABLE crab_billing_git_activations (
    repository uuid NOT NULL,
    sequence bigint NOT NULL,
    activation text NOT NULL,
    record bytea NOT NULL,
    provider_version text,
    provider_etag text,
    provider_last_modified_ms bigint NOT NULL,
    marker_last_modified_ms bigint NOT NULL,
    PRIMARY KEY (repository, sequence),
    UNIQUE (repository, activation),
    FOREIGN KEY (repository, sequence) REFERENCES crab_billing_git_publications(repository, sequence),
    CHECK (activation ~ '^[0-9a-f]{64}$'),
    CHECK (octet_length(record) >= 1 AND octet_length(record) <= 16384)
);

CREATE TABLE crab_billing_git_frontiers (
    repository uuid NOT NULL,
    activation text NOT NULL,
    organization uuid NOT NULL,
    ownership_epoch bigint NOT NULL,
    placement_generation bigint NOT NULL,
    transaction_id text NOT NULL,
    root_digest text NOT NULL,
    root_record bytea NOT NULL,
    ref_count integer NOT NULL,
    PRIMARY KEY (repository, activation),
    FOREIGN KEY (organization) REFERENCES crab_billing_accounts(organization),
    CHECK (activation ~ '^[0-9a-f]{64}$'),
    CHECK (ownership_epoch >= 0),
    CHECK (placement_generation > 0),
    CHECK (ref_count > 0),
    CHECK (root_digest ~ '^[0-9a-f]{64}$'),
    CHECK (octet_length(root_record) >= 1 AND octet_length(root_record) <= 8388608),
    CHECK (transaction_id ~ '^[0-9a-f]{64}$')
);

CREATE TABLE crab_billing_git_frontier_heads (
    repository uuid NOT NULL,
    activation text NOT NULL,
    ref_name text NOT NULL,
    head_record bytea NOT NULL,
    PRIMARY KEY (repository, activation, ref_name),
    FOREIGN KEY (repository, activation) REFERENCES crab_billing_git_frontiers(repository, activation),
    CHECK (octet_length(head_record) > 0)
);

CREATE TABLE crab_billing_credit_note_refunds (
    stripe_credit_note text NOT NULL,
    stripe_refund text NOT NULL,
    amount_cents bigint NOT NULL,
    PRIMARY KEY (stripe_credit_note, stripe_refund),
    FOREIGN KEY (stripe_credit_note) REFERENCES crab_billing_credit_notes(stripe_credit_note),
    CHECK (amount_cents > 0)
);
CREATE INDEX crab_billing_credit_note_refunds_refund ON crab_billing_credit_note_refunds (stripe_refund);

CREATE TABLE crab_billing_payment_adjustments (
    stripe_adjustment text NOT NULL,
    stripe_invoice text NOT NULL,
    stripe_invoice_payment text NOT NULL,
    stripe_charge text NOT NULL,
    kind text NOT NULL,
    amount_cents bigint NOT NULL,
    created_at bigint NOT NULL,
    status text NOT NULL,
    PRIMARY KEY (stripe_adjustment),
    FOREIGN KEY (stripe_invoice) REFERENCES crab_billing_periods(stripe_invoice),
    CHECK (amount_cents > 0),
    CHECK (created_at > 0),
    CHECK (kind = ANY (ARRAY['refund', 'dispute']))
);
CREATE INDEX crab_billing_adjustments_invoice ON crab_billing_payment_adjustments (stripe_invoice, kind, created_at DESC, stripe_adjustment);

CREATE TABLE crab_billing_dispute_balance_transactions (
    stripe_balance_transaction text NOT NULL,
    stripe_dispute text NOT NULL,
    currency text NOT NULL,
    amount bigint NOT NULL,
    fee bigint NOT NULL,
    net bigint NOT NULL,
    PRIMARY KEY (stripe_balance_transaction),
    FOREIGN KEY (stripe_dispute) REFERENCES crab_billing_payment_adjustments(stripe_adjustment)
);

CREATE TABLE crab_billing_asset_baselines (
    id uuid NOT NULL,
    repository uuid NOT NULL,
    organization uuid NOT NULL,
    ownership_epoch bigint NOT NULL,
    placement_generation bigint NOT NULL,
    provider_namespace text NOT NULL,
    prefix text NOT NULL,
    head_sequence bigint NOT NULL,
    head_digest text,
    cursor text,
    completed_at timestamptz,
    retirement_event uuid,
    PRIMARY KEY (id),
    UNIQUE (repository, ownership_epoch, placement_generation),
    FOREIGN KEY (organization) REFERENCES crab_billing_accounts(organization),
    CHECK ((head_sequence = 0) = (head_digest IS NULL)),
    CHECK ((cursor IS NULL) = (completed_at IS NOT NULL)),
    CHECK (head_digest ~ '^[0-9a-f]{64}$'),
    CHECK (head_sequence >= 0),
    CHECK (ownership_epoch >= 0),
    CHECK (placement_generation > 0)
);
CREATE UNIQUE INDEX crab_billing_active_asset_baseline ON crab_billing_asset_baselines (repository) WHERE retirement_event IS NULL;

CREATE TABLE crab_billing_asset_baseline_objects (
    baseline uuid NOT NULL,
    object_key text NOT NULL,
    sha256 text NOT NULL,
    encoded_bytes bigint NOT NULL,
    provider_etag text,
    provider_version text,
    provider_last_modified_ms bigint NOT NULL,
    PRIMARY KEY (baseline, object_key),
    FOREIGN KEY (baseline) REFERENCES crab_billing_asset_baselines(id) ON DELETE CASCADE,
    CHECK (encoded_bytes >= 0),
    CHECK (sha256 ~ '^[0-9a-f]{64}$')
);

CREATE TABLE crab_billing_asset_baseline_references (
    baseline uuid NOT NULL,
    reference text NOT NULL,
    object_key text NOT NULL,
    PRIMARY KEY (baseline, reference),
    FOREIGN KEY (baseline, object_key) REFERENCES crab_billing_asset_baseline_objects(baseline, object_key) ON DELETE CASCADE
);

CREATE TABLE crab_billing_payload_baselines (
    id uuid NOT NULL,
    repository uuid NOT NULL,
    organization uuid NOT NULL,
    ownership_epoch bigint NOT NULL,
    placement_generation bigint NOT NULL,
    provider_namespace text NOT NULL,
    prefix text NOT NULL,
    root_digest text NOT NULL,
    view_digest text NOT NULL,
    next_source integer NOT NULL DEFAULT 0,
    completed_at timestamptz,
    retirement_event uuid,
    source_sequence bigint,
    root_record bytea,
    frontier_digest text,
    projected_sequence bigint,
    projected_step bigint,
    projected_root_digest text,
    PRIMARY KEY (id),
    FOREIGN KEY (organization) REFERENCES crab_billing_accounts(organization),
    CHECK ((source_sequence IS NULL) = (root_record IS NULL)),
    CHECK ((source_sequence IS NULL) = (frontier_digest IS NULL)),
    CHECK (projected_sequence IS NULL OR source_sequence IS NOT NULL AND projected_sequence >= source_sequence AND completed_at IS NOT NULL),
    CHECK (projected_step >= projected_sequence),
    CHECK ((projected_sequence IS NULL) = (projected_step IS NULL)),
    CHECK ((projected_sequence IS NULL) = (projected_root_digest IS NULL)),
    CHECK (frontier_digest ~ '^[0-9a-f]{64}$'),
    CHECK (next_source >= 0),
    CHECK (ownership_epoch >= 0),
    CHECK (placement_generation > 0),
    CHECK (projected_root_digest ~ '^[0-9a-f]{64}$'),
    CHECK (root_digest ~ '^[0-9a-f]{64}$'),
    CHECK (octet_length(root_record) >= 1 AND octet_length(root_record) <= 8388608),
    CHECK (source_sequence >= 0),
    CHECK (view_digest ~ '^[0-9a-f]{64}$')
);
CREATE UNIQUE INDEX crab_billing_active_payload_baseline ON crab_billing_payload_baselines (repository) WHERE retirement_event IS NULL AND source_sequence IS NOT NULL;
CREATE UNIQUE INDEX crab_billing_anchored_payload_scope ON crab_billing_payload_baselines (repository, ownership_epoch, placement_generation) WHERE source_sequence IS NOT NULL;

CREATE TABLE crab_billing_payload_objects (
    baseline uuid NOT NULL,
    object_key text NOT NULL,
    family text NOT NULL,
    payload_bytes bigint NOT NULL,
    encoded_bytes bigint NOT NULL,
    provider_etag text,
    provider_version text,
    provider_last_modified_ms bigint NOT NULL,
    capture_sequence bigint NOT NULL,
    PRIMARY KEY (baseline, capture_sequence, object_key),
    CONSTRAINT crab_billing_payload_baseline_objects_baseline_fkey FOREIGN KEY (baseline) REFERENCES crab_billing_payload_baselines(id) ON DELETE CASCADE,
    CONSTRAINT crab_billing_payload_baseline_objects_check CHECK (encoded_bytes >= payload_bytes),
    CONSTRAINT crab_billing_payload_baseline_objects_family_check CHECK (family = ANY (ARRAY['git', 'xet', 'lfs'])),
    CONSTRAINT crab_billing_payload_baseline_objects_payload_bytes_check CHECK (payload_bytes >= 0),
    CHECK (capture_sequence >= 0)
);

CREATE TABLE crab_billing_asset_projections (
    baseline uuid NOT NULL,
    sequence bigint NOT NULL,
    digest text,
    PRIMARY KEY (baseline),
    FOREIGN KEY (baseline) REFERENCES crab_billing_asset_baselines(id) ON DELETE CASCADE,
    CHECK ((sequence = 0) = (digest IS NULL)),
    CHECK (digest ~ '^[0-9a-f]{64}$'),
    CHECK (sequence >= 0)
);

CREATE TABLE crab_billing_asset_projected_objects (
    baseline uuid NOT NULL,
    object_key text NOT NULL,
    sha256 text NOT NULL,
    encoded_bytes bigint NOT NULL,
    provider_etag text,
    provider_version text,
    provider_last_modified_ms bigint NOT NULL,
    PRIMARY KEY (baseline, object_key),
    FOREIGN KEY (baseline) REFERENCES crab_billing_asset_projections(baseline) ON DELETE CASCADE,
    CHECK (encoded_bytes >= 0),
    CHECK (sha256 ~ '^[0-9a-f]{64}$')
);

CREATE TABLE crab_billing_asset_intervals (
    baseline uuid NOT NULL,
    reference text NOT NULL,
    object_key text NOT NULL,
    opened_sequence bigint NOT NULL,
    closed_sequence bigint,
    PRIMARY KEY (baseline, reference, opened_sequence),
    FOREIGN KEY (baseline, object_key) REFERENCES crab_billing_asset_projected_objects(baseline, object_key) ON DELETE CASCADE,
    CHECK (closed_sequence > opened_sequence),
    CHECK (opened_sequence >= 0)
);
CREATE UNIQUE INDEX crab_billing_asset_open_reference ON crab_billing_asset_intervals (baseline, reference) WHERE closed_sequence IS NULL;

CREATE TABLE crab_billing_catalog_cursors (
    organization uuid NOT NULL,
    cursor text NOT NULL DEFAULT '{}',
    PRIMARY KEY (organization),
    FOREIGN KEY (organization) REFERENCES crab_billing_accounts(organization)
);

CREATE TABLE crab_billing_repository_lifecycle (
    organization uuid NOT NULL,
    repository uuid NOT NULL,
    ownership_epoch bigint NOT NULL,
    action text NOT NULL,
    event uuid NOT NULL,
    catalog_revision bigint NOT NULL,
    recorded_at_ms bigint NOT NULL,
    observed_by_ms bigint NOT NULL DEFAULT floor(EXTRACT(epoch FROM statement_timestamp()) * 1000::numeric)::bigint,
    PRIMARY KEY (organization, repository, ownership_epoch, action),
    FOREIGN KEY (organization) REFERENCES crab_billing_accounts(organization),
    CONSTRAINT crab_billing_repository_lifecycle_action_check CHECK (action = ANY (ARRAY['deleted', 'restored', 'transferred_out', 'transferred_in'])),
    CHECK (catalog_revision > 0),
    CHECK (observed_by_ms > 0),
    CHECK (ownership_epoch >= 0),
    CHECK (recorded_at_ms > 0)
);
CREATE INDEX crab_billing_transfer_clock_observations ON crab_billing_repository_lifecycle (repository, event) WHERE action = ANY (ARRAY['transferred_out', 'transferred_in']);

CREATE TABLE crab_billing_payload_baseline_heads (
    baseline uuid NOT NULL,
    ref_name text NOT NULL,
    head_record bytea NOT NULL,
    PRIMARY KEY (baseline, ref_name),
    FOREIGN KEY (baseline) REFERENCES crab_billing_payload_baselines(id) ON DELETE CASCADE,
    CHECK (octet_length(head_record) > 0)
);

CREATE TABLE crab_billing_payload_intervals (
    baseline uuid NOT NULL,
    object_key text NOT NULL,
    opened_sequence bigint NOT NULL,
    closed_sequence bigint,
    PRIMARY KEY (baseline, object_key, opened_sequence),
    FOREIGN KEY (baseline, opened_sequence, object_key) REFERENCES crab_billing_payload_objects(baseline, capture_sequence, object_key) ON DELETE CASCADE,
    CHECK (closed_sequence > opened_sequence)
);
CREATE UNIQUE INDEX crab_billing_open_payload_interval ON crab_billing_payload_intervals (baseline, object_key) WHERE closed_sequence IS NULL;
CREATE INDEX crab_billing_payload_interval_retirement ON crab_billing_payload_intervals (baseline, closed_sequence) WHERE closed_sequence IS NOT NULL;

CREATE TABLE crab_billing_payload_replay_heads (
    baseline uuid NOT NULL,
    ref_name text NOT NULL,
    head_record bytea NOT NULL,
    PRIMARY KEY (baseline, ref_name),
    FOREIGN KEY (baseline) REFERENCES crab_billing_payload_baselines(id) ON DELETE CASCADE,
    CHECK (octet_length(head_record) > 0)
);

CREATE TABLE crab_billing_root_transitions (
    repository uuid NOT NULL,
    organization uuid NOT NULL,
    ownership_epoch bigint NOT NULL,
    placement_generation bigint NOT NULL,
    before_digest text NOT NULL,
    after_digest text NOT NULL,
    before_record bytea NOT NULL,
    after_record bytea NOT NULL,
    before_etag text,
    before_version text,
    prepared_sequence bigint,
    observed_sequence bigint,
    provider_etag text,
    provider_version text,
    provider_last_modified_ms bigint,
    recovered boolean,
    superseded_at timestamptz,
    PRIMARY KEY (repository, ownership_epoch, placement_generation, after_digest),
    FOREIGN KEY (organization) REFERENCES crab_billing_accounts(organization),
    CHECK (after_digest ~ '^[0-9a-f]{64}$'),
    CHECK (octet_length(after_record) >= 1 AND octet_length(after_record) <= 8388608),
    CHECK (before_digest ~ '^[0-9a-f]{64}$'),
    CHECK (octet_length(before_record) >= 1 AND octet_length(before_record) <= 8388608),
    CHECK (before_digest <> after_digest),
    CHECK (provider_last_modified_ms IS NOT NULL OR observed_sequence IS NULL AND provider_etag IS NULL AND provider_version IS NULL),
    CHECK ((provider_last_modified_ms IS NULL) = (recovered IS NULL)),
    CHECK (superseded_at IS NULL OR provider_last_modified_ms IS NULL),
    CHECK (observed_sequence >= 0),
    CHECK (ownership_epoch >= 0),
    CHECK (placement_generation > 0),
    CHECK (prepared_sequence >= 0)
);
CREATE INDEX crab_billing_confirmed_root_predecessor ON crab_billing_root_transitions (repository, ownership_epoch, placement_generation, before_digest) WHERE provider_last_modified_ms IS NOT NULL;

CREATE TABLE crab_billing_payload_steps (
    baseline uuid NOT NULL,
    step bigint NOT NULL,
    source text NOT NULL,
    native_sequence bigint NOT NULL,
    before_digest text NOT NULL,
    after_digest text NOT NULL,
    evidence_digest text NOT NULL,
    applied boolean NOT NULL DEFAULT false,
    PRIMARY KEY (baseline, step),
    FOREIGN KEY (baseline) REFERENCES crab_billing_payload_baselines(id) ON DELETE CASCADE,
    CHECK (after_digest ~ '^[0-9a-f]{64}$'),
    CHECK (before_digest ~ '^[0-9a-f]{64}$'),
    CHECK ((source = 'git') = (before_digest = after_digest)),
    CHECK (evidence_digest ~ '^[0-9a-f]{64}$'),
    CHECK (native_sequence >= 0),
    CHECK (source = ANY (ARRAY['git', 'root'])),
    CHECK (step > 0)
);

CREATE TABLE crab_billing_history_retirements (
    repository uuid NOT NULL,
    organization uuid NOT NULL,
    ownership_epoch bigint NOT NULL,
    placement_generation bigint NOT NULL,
    before_digest text NOT NULL,
    fence_id text NOT NULL,
    expires_at bigint NOT NULL,
    keep_last integer NOT NULL,
    entered_digest text NOT NULL,
    retired_digest text NOT NULL,
    released_digest text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT statement_timestamp(),
    state text NOT NULL DEFAULT 'queued',
    captures_pruned_at timestamptz,
    reclamation jsonb,
    sweep_finished_at timestamptz,
    reclaim_retry_at timestamptz NOT NULL DEFAULT '-infinity'::timestamptz,
    reclaimed_at timestamptz,
    PRIMARY KEY (repository, before_digest),
    FOREIGN KEY (organization) REFERENCES crab_billing_accounts(organization),
    CHECK (before_digest ~ '^[0-9a-f]{64}$'),
    CHECK (captures_pruned_at IS NULL OR state = 'applied'),
    CHECK (reclamation IS NULL OR captures_pruned_at IS NOT NULL AND reclaimed_at IS NULL),
    CHECK (sweep_finished_at IS NULL OR reclamation IS NOT NULL),
    CHECK (reclaimed_at IS NULL OR captures_pruned_at IS NOT NULL),
    CHECK (entered_digest ~ '^[0-9a-f]{64}$'),
    CHECK (expires_at > 0),
    CHECK (fence_id ~ '^[0-9a-f]{64}$'),
    CHECK (keep_last > 0),
    CHECK (ownership_epoch >= 0),
    CHECK (placement_generation > 0),
    CHECK (released_digest ~ '^[0-9a-f]{64}$'),
    CHECK (retired_digest ~ '^[0-9a-f]{64}$'),
    CHECK (state = ANY (ARRAY['queued', 'applied', 'superseded']))
);
CREATE UNIQUE INDEX crab_billing_one_history_retirement ON crab_billing_history_retirements (repository) WHERE state = 'queued';
CREATE INDEX crab_billing_history_captures_pending ON crab_billing_history_retirements (repository, placement_generation, created_at, before_digest) WHERE state = 'applied' AND captures_pruned_at IS NULL;
CREATE UNIQUE INDEX crab_billing_one_history_sweep ON crab_billing_history_retirements (repository) WHERE reclamation IS NOT NULL;
CREATE INDEX crab_billing_history_sweeps_due ON crab_billing_history_retirements (repository, placement_generation, captures_pruned_at) WHERE captures_pruned_at IS NOT NULL AND reclaimed_at IS NULL;

CREATE TABLE crab_billing_delivery_coverage (
    organization uuid NOT NULL,
    period_start bigint NOT NULL,
    period_end bigint NOT NULL,
    active_start bigint NOT NULL,
    active_end bigint NOT NULL,
    meter_revision integer NOT NULL,
    audit_digest text NOT NULL,
    approved_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    frozen_at timestamptz,
    PRIMARY KEY (organization, period_start),
    FOREIGN KEY (organization) REFERENCES crab_billing_accounts(organization),
    CHECK (audit_digest ~ '^[0-9a-f]{64}$'),
    CHECK (period_start <= active_start AND active_start < active_end AND active_end <= period_end),
    CHECK (meter_revision > 0)
);

CREATE TABLE crab_billing_storage_coverage (
    organization uuid NOT NULL,
    period_start bigint NOT NULL,
    period_end bigint NOT NULL,
    active_start bigint NOT NULL,
    active_end bigint NOT NULL,
    audit_digest text NOT NULL,
    manifest jsonb NOT NULL,
    approved_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    retry_after timestamptz NOT NULL DEFAULT clock_timestamp(),
    certified_at timestamptz,
    PRIMARY KEY (organization, period_start),
    FOREIGN KEY (organization) REFERENCES crab_billing_accounts(organization),
    CHECK (audit_digest ~ '^[0-9a-f]{64}$'),
    CHECK (period_start <= active_start AND active_start < active_end AND active_end <= period_end)
);

CREATE TABLE crab_billing_deployments (
    fingerprint text NOT NULL,
    audit_digest text NOT NULL,
    approved_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (fingerprint),
    CHECK (audit_digest ~ '^[0-9a-f]{64}$'),
    CHECK (fingerprint ~ '^[0-9a-f]{64}$')
);

CREATE TABLE crab_billing_activations (
    organization uuid NOT NULL,
    setup_attempt uuid NOT NULL,
    authorizing_actor uuid NOT NULL,
    deployment text NOT NULL,
    activated_at bigint NOT NULL,
    scopes jsonb NOT NULL,
    PRIMARY KEY (organization),
    UNIQUE (setup_attempt),
    FOREIGN KEY (deployment) REFERENCES crab_billing_deployments(fingerprint),
    FOREIGN KEY (organization) REFERENCES crab_billing_accounts(organization),
    CHECK (activated_at > 0),
    CHECK (jsonb_typeof(scopes) = 'array')
);

CREATE TABLE crab_billing_repository_inceptions (
    repository uuid NOT NULL,
    organization uuid NOT NULL,
    payload_baseline uuid NOT NULL,
    asset_baseline uuid NOT NULL,
    verified_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (repository),
    UNIQUE (asset_baseline),
    UNIQUE (payload_baseline),
    FOREIGN KEY (asset_baseline) REFERENCES crab_billing_asset_baselines(id),
    FOREIGN KEY (organization) REFERENCES crab_billing_accounts(organization),
    FOREIGN KEY (payload_baseline) REFERENCES crab_billing_payload_baselines(id)
);

CREATE TABLE crab_billing_restoration_captures (
    payload_baseline uuid NOT NULL,
    asset_baseline uuid NOT NULL,
    deletion_event uuid NOT NULL,
    root_etag text,
    root_version text,
    PRIMARY KEY (payload_baseline),
    UNIQUE (asset_baseline),
    FOREIGN KEY (asset_baseline) REFERENCES crab_billing_asset_baselines(id) ON DELETE CASCADE,
    FOREIGN KEY (payload_baseline) REFERENCES crab_billing_payload_baselines(id) ON DELETE CASCADE,
    CHECK (root_etag IS NOT NULL OR root_version IS NOT NULL)
);

CREATE TABLE crab_billing_repository_retirements (
    payload_baseline uuid NOT NULL,
    asset_baseline uuid NOT NULL,
    event uuid NOT NULL,
    git_sequence bigint NOT NULL,
    root_digest text NOT NULL,
    asset_sequence bigint NOT NULL,
    asset_digest text,
    verified_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (payload_baseline),
    UNIQUE (asset_baseline),
    FOREIGN KEY (asset_baseline) REFERENCES crab_billing_asset_baselines(id) ON DELETE CASCADE,
    FOREIGN KEY (payload_baseline) REFERENCES crab_billing_payload_baselines(id) ON DELETE CASCADE,
    CHECK (asset_digest ~ '^[0-9a-f]{64}$'),
    CHECK (asset_sequence >= 0),
    CHECK ((asset_sequence = 0) = (asset_digest IS NULL)),
    CHECK (git_sequence >= 0),
    CHECK (root_digest ~ '^[0-9a-f]{64}$')
);

CREATE TABLE crab_billing_repository_imports (
    payload_baseline uuid NOT NULL,
    asset_baseline uuid NOT NULL,
    root_etag text,
    root_version text,
    published_at_ms bigint,
    PRIMARY KEY (payload_baseline),
    UNIQUE (asset_baseline),
    FOREIGN KEY (asset_baseline) REFERENCES crab_billing_asset_baselines(id) ON DELETE CASCADE,
    FOREIGN KEY (payload_baseline) REFERENCES crab_billing_payload_baselines(id) ON DELETE CASCADE,
    CHECK (root_etag IS NOT NULL OR root_version IS NOT NULL),
    CHECK (published_at_ms > 0)
);

CREATE TABLE crab_billing_repository_transfers (
    prepared_revision bigint NOT NULL CHECK (prepared_revision > 0),
    event uuid NOT NULL,
    repository uuid NOT NULL,
    source uuid NOT NULL,
    destination uuid NOT NULL,
    outgoing_epoch bigint NOT NULL,
    incoming_epoch bigint NOT NULL,
    placement_generation bigint NOT NULL,
    provider_namespace text NOT NULL,
    prefix text NOT NULL,
    old_payload uuid NOT NULL,
    old_asset uuid NOT NULL,
    git_sequence bigint NOT NULL,
    root_record bytea NOT NULL,
    view_digest text NOT NULL,
    frontier_digest text NOT NULL,
    root_etag text,
    root_version text,
    ref_names text[] NOT NULL,
    ref_records bytea[] NOT NULL,
    asset_sequence bigint NOT NULL,
    asset_digest text,
    new_payload uuid,
    new_asset uuid,
    committed_at_ms bigint,
    PRIMARY KEY (event),
    UNIQUE (new_asset),
    UNIQUE (new_payload),
    UNIQUE (repository, incoming_epoch),
    FOREIGN KEY (destination) REFERENCES crab_billing_accounts(organization),
    FOREIGN KEY (new_asset) REFERENCES crab_billing_asset_baselines(id),
    FOREIGN KEY (new_payload) REFERENCES crab_billing_payload_baselines(id),
    FOREIGN KEY (old_asset) REFERENCES crab_billing_asset_baselines(id),
    FOREIGN KEY (old_payload) REFERENCES crab_billing_payload_baselines(id),
    FOREIGN KEY (source) REFERENCES crab_billing_accounts(organization),
    CHECK (asset_digest ~ '^[0-9a-f]{64}$'),
    CHECK (asset_sequence >= 0),
    CHECK (incoming_epoch > outgoing_epoch),
    CHECK (source <> destination),
    CHECK (root_etag IS NOT NULL OR root_version IS NOT NULL),
    CHECK (cardinality(ref_names) = cardinality(ref_records)),
    CHECK ((asset_sequence = 0) = (asset_digest IS NULL)),
    CHECK ((new_payload IS NULL) = (new_asset IS NULL)),
    CHECK (committed_at_ms > 0),
    CHECK (frontier_digest ~ '^[0-9a-f]{64}$'),
    CHECK (git_sequence >= 0),
    CHECK (outgoing_epoch >= 0),
    CHECK (placement_generation > 0),
    CHECK (octet_length(root_record) >= 1 AND octet_length(root_record) <= 8388608),
    CHECK (view_digest ~ '^[0-9a-f]{64}$')
);

CREATE UNIQUE INDEX crab_billing_pending_transfer ON crab_billing_repository_transfers (repository)
    WHERE new_payload IS NULL;

CREATE TABLE crab_billing_lfs_upload_protection (
    repository uuid NOT NULL,
    placement_generation bigint NOT NULL,
    object_key text NOT NULL,
    protected_at timestamptz NOT NULL,
    expiry_retry_at timestamptz NOT NULL DEFAULT '-infinity'::timestamptz,
    PRIMARY KEY (repository, placement_generation, object_key),
    CHECK (placement_generation > 0)
);
CREATE INDEX crab_billing_lfs_upload_expiry_due ON crab_billing_lfs_upload_protection (repository, placement_generation, protected_at);

CREATE TABLE crab_billing_invoice_operations (
    organization uuid NOT NULL,
    period_start bigint NOT NULL,
    step text NOT NULL,
    request_digest text NOT NULL,
    started_at timestamptz NOT NULL,
    stripe_draft text,
    stripe_invoice_item text,
    PRIMARY KEY (organization, period_start, step),
    FOREIGN KEY (organization, period_start) REFERENCES crab_billing_periods(organization, period_start),
    CHECK (stripe_draft IS NULL OR step = 'draft' AND stripe_draft ~ '^in_[a-zA-Z0-9_]+$'),
    CHECK (stripe_invoice_item IS NULL OR (step = ANY (ARRAY['line-team', 'line-storage', 'line-downloads'])) AND stripe_invoice_item ~ '^ii_[a-zA-Z0-9_]+$'),
    CHECK (request_digest ~ '^[0-9a-f]{64}$'),
    CHECK (step = ANY (ARRAY['draft', 'line-team', 'line-storage', 'line-downloads', 'finalize']))
);

CREATE TABLE crab_billing_egress (
    organization uuid NOT NULL,
    bytes_per_second bigint NOT NULL,
    epoch_second bigint NOT NULL DEFAULT 0,
    reserved_bytes bigint NOT NULL DEFAULT 0,
    PRIMARY KEY (organization),
    FOREIGN KEY (organization) REFERENCES crab_billing_accounts(organization),
    CHECK (bytes_per_second > 0),
    CHECK (reserved_bytes >= 0)
);

CREATE TABLE crab_billing_upload_limits (
    organization uuid NOT NULL,
    max_concurrent integer NOT NULL,
    staging_bytes bigint NOT NULL,
    PRIMARY KEY (organization),
    FOREIGN KEY (organization) REFERENCES crab_billing_accounts(organization),
    CHECK (max_concurrent > 0),
    CHECK (staging_bytes > 0)
);

CREATE TABLE crab_billing_multipart (
    upload uuid NOT NULL,
    organization uuid NOT NULL,
    repository uuid NOT NULL,
    closing boolean NOT NULL DEFAULT false,
    initiated bigint NOT NULL CHECK (initiated >= 0),
    PRIMARY KEY (upload),
    FOREIGN KEY (organization) REFERENCES crab_billing_upload_limits(organization)
);

CREATE TABLE crab_billing_uploads (
    attempt uuid NOT NULL,
    organization uuid NOT NULL,
    repository uuid NOT NULL,
    worker uuid NOT NULL,
    started_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    reserved_bytes bigint NOT NULL,
    multipart uuid,
    part_key text,
    stored boolean NOT NULL DEFAULT false,
    PRIMARY KEY (attempt),
    FOREIGN KEY (multipart) REFERENCES crab_billing_multipart(upload) ON DELETE CASCADE,
    FOREIGN KEY (organization) REFERENCES crab_billing_upload_limits(organization),
    CHECK ((multipart IS NULL) = (part_key IS NULL)),
    CHECK (NOT stored OR multipart IS NOT NULL),
    CHECK (reserved_bytes >= 0)
);
CREATE INDEX crab_billing_uploads_by_payer ON crab_billing_uploads (organization);
CREATE INDEX crab_billing_parts ON crab_billing_uploads (multipart, part_key) WHERE multipart IS NOT NULL;

-- Retain review evidence after the attempt or its multipart parent is gone.
CREATE TABLE crab_billing_upload_recoveries (
    attempt uuid PRIMARY KEY,
    organization uuid NOT NULL REFERENCES crab_billing_upload_limits(organization),
    repository uuid NOT NULL,
    worker uuid NOT NULL,
    reserved_bytes bigint NOT NULL CHECK (reserved_bytes >= 0),
    multipart uuid,
    part_key text,
    started_at timestamptz NOT NULL,
    audit_digest text NOT NULL CHECK (audit_digest ~ '^[0-9a-f]{64}$'),
    recovered_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    CHECK ((multipart IS NULL) = (part_key IS NULL))
);

CREATE FUNCTION crab_billing_preserve_seal() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.coverage_digest IS NOT NULL AND
        (OLD.organization, OLD.period_start, OLD.period_end, OLD.active_start, OLD.active_end,
         OLD.stored_byte_seconds, OLD.downloaded_bytes, OLD.measured_through, OLD.coverage_digest)
        IS DISTINCT FROM
        (NEW.organization, NEW.period_start, NEW.period_end, NEW.active_start, NEW.active_end,
         NEW.stored_byte_seconds, NEW.downloaded_bytes, NEW.measured_through, NEW.coverage_digest) THEN
        RAISE EXCEPTION 'sealed Crab billing periods are immutable';
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER crab_billing_period_seal BEFORE UPDATE ON crab_billing_periods
    FOR EACH ROW EXECUTE FUNCTION crab_billing_preserve_seal();

CREATE FUNCTION crab_billing_preserve_terminal_delivery() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    frozen_through bigint;
BEGIN
    IF TG_OP = 'INSERT' THEN
        IF NOT NEW.export THEN
            SELECT delivery_frozen_through INTO frozen_through FROM crab_billing_accounts
                WHERE organization = NEW.organization FOR SHARE;
            IF NEW.admitted_at < frozen_through THEN
                RAISE EXCEPTION 'Crab billing delivery period is frozen';
            END IF;
        END IF;
        RETURN NEW;
    END IF;
    IF OLD.terminal AND (TG_OP = 'DELETE' OR NEW IS DISTINCT FROM OLD) THEN
        RAISE EXCEPTION 'terminal Crab billing delivery evidence is immutable';
    END IF;
    IF TG_OP = 'DELETE' THEN
        RETURN OLD;
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER crab_billing_terminal_delivery BEFORE INSERT OR UPDATE OR DELETE ON crab_billing_deliveries
    FOR EACH ROW EXECUTE FUNCTION crab_billing_preserve_terminal_delivery();

CREATE VIEW crab_billing_applied_payload_clocks AS
SELECT s.baseline,s.step,s.evidence_digest,
       COALESCE(g.provider_last_modified_ms,r.provider_last_modified_ms) AS observed_at_ms,
       COALESCE(g.provider_etag,r.provider_etag) AS provider_etag,
       COALESCE(g.provider_version,r.provider_version) AS provider_version
FROM crab_billing_payload_steps s JOIN crab_billing_payload_baselines b ON b.id=s.baseline
LEFT JOIN crab_billing_git_publications p ON s.source='git' AND
    (p.organization,p.repository,p.ownership_epoch,p.placement_generation,p.sequence) =
    (b.organization,b.repository,b.ownership_epoch,b.placement_generation,s.native_sequence)
LEFT JOIN crab_billing_git_activations g ON (g.repository,g.sequence,g.activation) =
    (p.repository,p.sequence,s.evidence_digest)
LEFT JOIN crab_billing_root_transitions r ON s.source='root' AND
    (r.organization,r.repository,r.ownership_epoch,r.placement_generation,r.before_digest,r.after_digest) =
    (b.organization,b.repository,b.ownership_epoch,b.placement_generation,s.before_digest,s.after_digest)
    AND r.prepared_sequence=s.native_sequence AND r.observed_sequence=s.native_sequence
    AND r.superseded_at IS NULL AND s.evidence_digest=r.after_digest
WHERE s.applied;

-- An incomplete writer is permanently fenced. The only remaining transition
-- is to accept the existing checkpoint unchanged under a recorded review.
CREATE FUNCTION crab_billing_review_fenced_delivery() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP <> 'INSERT' AND OLD.incomplete THEN
        IF TG_OP = 'DELETE' OR NEW.waiver_digest IS NULL OR
            (to_jsonb(NEW) - ARRAY['terminal','incomplete','waiver_digest','waived_at']) IS DISTINCT FROM
            (to_jsonb(OLD) - ARRAY['terminal','incomplete','waiver_digest','waived_at']) THEN
            RAISE EXCEPTION 'fenced Crab billing delivery evidence is immutable';
        END IF;
    ELSIF TG_OP <> 'DELETE' AND NEW.waiver_digest IS NOT NULL
          AND (TG_OP = 'INSERT' OR NOT OLD.terminal) THEN
        RAISE EXCEPTION 'only a fenced Crab billing delivery can be waived';
    END IF;
    IF TG_OP = 'DELETE' THEN
        RETURN OLD;
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER crab_billing_delivery_review BEFORE INSERT OR UPDATE OR DELETE ON crab_billing_deliveries
    FOR EACH ROW EXECUTE FUNCTION crab_billing_review_fenced_delivery();

-- Serialize only the allocation, never the response body or the wait for
-- the next window. Reconfiguring a payer must not replenish the same second.
CREATE FUNCTION crab_billing_reserve_egress(payer uuid, requested integer, segment_end bigint)
RETURNS TABLE (granted integer, valid_micros bigint) LANGUAGE plpgsql AS $$
DECLARE
    budget crab_billing_egress%ROWTYPE;
    sampled bigint;
    tick bigint;
BEGIN
    SELECT * INTO budget FROM crab_billing_egress WHERE organization = payer FOR UPDATE;
    sampled := (EXTRACT(epoch FROM clock_timestamp()) * 1000000)::bigint;
    tick := sampled / 1000000;
    -- An empty result seals this segment. A NULL grant means this test
    -- payer has no rate set, but the same clock still fences its output.
    IF tick >= segment_end THEN
        RETURN;
    END IF;
    valid_micros := 1000000 - sampled % 1000000;
    IF budget.organization IS NULL THEN
        RETURN NEXT;
        RETURN;
    END IF;
    IF tick > budget.epoch_second THEN
        budget.reserved_bytes := 0;
    END IF;
    granted := 0;
    IF tick >= budget.epoch_second AND budget.reserved_bytes < budget.bytes_per_second AND requested > 0 THEN
        granted := LEAST(requested, budget.bytes_per_second - budget.reserved_bytes);
        UPDATE crab_billing_egress SET epoch_second = tick,
            reserved_bytes = budget.reserved_bytes + granted WHERE organization = payer;
    END IF;
    RETURN NEXT;
END;
$$;

-- NULL means unconfigured. Serialize admissions and growth with policy
-- edits. Read the attempts in a fresh snapshot AFTER getting the lock.
CREATE FUNCTION crab_billing_reserve_upload(
    payer uuid, repo uuid, process_id uuid, ticket uuid, requested bigint, resizing boolean
) RETURNS boolean LANGUAGE plpgsql VOLATILE AS $$
DECLARE
    budget crab_billing_upload_limits%ROWTYPE;
    used bigint;
    active bigint;
    previous bigint;
BEGIN
    SELECT * INTO budget FROM crab_billing_upload_limits WHERE organization=payer FOR UPDATE;
    IF NOT FOUND THEN
        IF resizing THEN RETURN false; END IF;
        RETURN NULL;
    END IF;
    IF current_setting('transaction_isolation') <> 'read committed' THEN
        RAISE EXCEPTION 'upload reservations require read committed';
    END IF;

    IF resizing THEN
        SELECT reserved_bytes INTO previous FROM crab_billing_uploads
        WHERE attempt=ticket AND organization=payer AND repository=repo AND worker=process_id AND multipart IS NULL;
        IF NOT FOUND THEN RETURN false; END IF;
    END IF;
    SELECT count(*) FILTER (WHERE NOT stored), COALESCE(sum(reserved_bytes), 0) INTO active, used
    FROM crab_billing_uploads WHERE organization=payer AND attempt<>ticket;
    IF (NOT resizing AND active >= budget.max_concurrent)
       OR (requested > COALESCE(previous, -1) AND requested > budget.staging_bytes - used)
    THEN
        RETURN false;
    END IF;
    IF resizing THEN
        UPDATE crab_billing_uploads SET reserved_bytes=requested WHERE attempt=ticket;
        RETURN FOUND;
    END IF;
    INSERT INTO crab_billing_uploads(attempt,organization,repository,worker,reserved_bytes)
    VALUES(ticket,payer,repo,process_id,requested);
    RETURN true;
END;
$$;
