// Package data holds the JSON bodies the monitor reads, decoded as the
// engine writes them (views.rs bodies, `zdx service status --json`,
// `zdx jobs list --scheduler --json`), and the quota rows of the shared quota
// package. Types only: every value is derived in Rust or the shared Go
// module, and the monitor shows it without re-deriving it.
package data

import (
	"encoding/json"

	"github.com/tallesborges/zdx/apps/shared/quota"
	"github.com/tallesborges/zdx/apps/shared/service"
	"github.com/tallesborges/zdx/apps/shared/transcript"
)

// Thread views and their parts are the shared transcript types.
type (
	RunStatus      = transcript.RunStatus
	ThreadList     = transcript.ThreadList
	WorkerRollup   = transcript.WorkerRollup
	ThreadListItem = transcript.ThreadListItem
	ContextReading = transcript.ContextReading
	Thread         = transcript.Thread
	Activity       = transcript.Activity
	Attachment     = transcript.Attachment
	ToolView       = transcript.ToolView
	ToolFact       = transcript.ToolFact
	ToolHead       = transcript.ToolHead
	ToolBody       = transcript.ToolBody
	OutputStream   = transcript.OutputStream
	MatchFile      = transcript.MatchFile
	MatchLine      = transcript.MatchLine
	PathEntry      = transcript.PathEntry
	DiffLine       = transcript.DiffLine
)

// Agent is one active run (`active_agents`).
type Agent struct {
	PID            uint32    `json:"pid"`
	ThreadID       *string   `json:"thread_id"`
	ParentThreadID *string   `json:"parent_thread_id"`
	Surface        *string   `json:"surface"`
	Role           *string   `json:"role"`
	Model          *string   `json:"model"`
	Provider       *string   `json:"provider"`
	Account        *string   `json:"account"`
	Thinking       *string   `json:"thinking"`
	Uptime         string    `json:"uptime"`
	Run            RunStatus `json:"run"`
}

// ThreadContext is `thread_context`: how full a thread's context window was
// at its last recorded request (the orchestrator's worker context estimate).
// Context is nil when no request recorded input tokens.
type ThreadContext struct {
	// SourceID is the thread the reading comes from (one alias hop).
	SourceID string          `json:"source_id"`
	Context  *ContextReading `json:"context"`
	// ConfigError says why a custom provider's limit is unknown: the views
	// root's config did not load.
	ConfigError *string `json:"config_error"`
}

// Snapshot is `monitor_snapshot` (active agents come from their own view,
// quotas from the shared quota package).
type Snapshot struct {
	GeneratedAt         string              `json:"generated_at"`
	Services            []SnapshotService   `json:"services"`
	BackgroundProcesses []BackgroundProcess `json:"background_processes"`
	// Config is nil when the root's config did not load in time;
	// ConfigError says why.
	Config      *MonitorConfig `json:"config"`
	ConfigError *string        `json:"config_error"`
}

// SnapshotService is a service row of the snapshot.
type SnapshotService struct {
	Name      string  `json:"name"`
	Running   bool    `json:"running"`
	Installed bool    `json:"installed"`
	PID       *uint32 `json:"pid"`
	Uptime    *string `json:"uptime"`
}

// BackgroundProcess is a running `background: true` process.
type BackgroundProcess struct {
	ID       string  `json:"id"`
	PID      uint32  `json:"pid"`
	ThreadID *string `json:"thread_id"`
	Command  string  `json:"command"`
	Uptime   string  `json:"uptime"`
}

// MonitorConfig is the config summary of the views root.
type MonitorConfig struct {
	Model            string        `json:"model"`
	ModelMode        *string       `json:"model_mode"`
	Thinking         string        `json:"thinking"`
	MaxTokens        *uint32       `json:"max_tokens"`
	SubagentsEnabled bool          `json:"subagents_enabled"`
	ModeCount        int           `json:"mode_count"`
	HelperModels     []HelperModel `json:"helper_models"`
	ServerEnabled    bool          `json:"server_enabled"`
	ServerPort       int           `json:"server_port"`
}

// HelperModel is one helper role and its model.
type HelperModel struct {
	Role  string `json:"role"`
	Model string `json:"model"`
}

// JobSchedule is a job's schedule (`kind`: manual, recurring, once; apps/shared/jobs).
type JobSchedule struct {
	Kind  string  `json:"kind"`
	Cron  *string `json:"cron,omitempty"`
	RunAt *string `json:"run_at,omitempty"`
}

// LastRun is a job's latest final outcome.
type LastRun struct {
	RunID        string  `json:"run_id"`
	Trigger      string  `json:"trigger"`
	Outcome      string  `json:"outcome"`
	ScheduledFor *string `json:"scheduled_for"`
	FinishedAt   string  `json:"finished_at"`
	Error        *string `json:"error"`
	ThreadID     *string `json:"thread_id"`
}

// JobRun is one run (all its attempts) of a job: one entry of `zdx jobs
// history NAME --json` (jobs::history::RecentRun), newest first.
type JobRun struct {
	RunID        *string   `json:"run_id"`
	Trigger      string    `json:"trigger"`
	Outcome      string    `json:"outcome"`
	Attempts     uint32    `json:"attempts"`
	ScheduledFor *string   `json:"scheduled_for"`
	StartedAt    string    `json:"started_at"`
	FinishedAt   string    `json:"finished_at"`
	Error        *string   `json:"error"`
	ThreadID     *string   `json:"thread_id"`
	Posts        []JobPost `json:"posts"`
}

// JobPost is one message or file a run posted to a chat.
type JobPost struct {
	TS             string  `json:"ts"`
	TargetThreadID string  `json:"target_thread_id"`
	ChatID         int64   `json:"chat_id"`
	TopicID        *int64  `json:"topic_id"`
	MessageID      int64   `json:"message_id"`
	URL            *string `json:"url"`
	// FileName names a sent document; nil for a text message.
	FileName *string `json:"file_name"`
	// UserMessagesAfter is nil when the conversation thread was not read.
	UserMessagesAfter *int `json:"user_messages_after"`
}

// Subscription is one account's quota row, as quota.Subscriptions builds it
// from a quota.Fetch snapshot (the row contract the shared quota package
// records).
type Subscription = quota.Subscription

// QuotaWindow is one quota window.
type QuotaWindow = quota.SubscriptionWindow

// QuotaHistory is the daily use of one quota window (shared quota history).
type QuotaHistory = quota.WindowHistory

// Usage is `usage_report`.
type Usage struct {
	Days               uint32         `json:"days"`
	Requests           uint64         `json:"requests"`
	Tokens             uint64         `json:"tokens"`
	Input              uint64         `json:"input"`
	Output             uint64         `json:"output"`
	CacheRead          uint64         `json:"cache_read"`
	CacheWrite         uint64         `json:"cache_write"`
	BilledUSD          float64        `json:"billed_usd"`
	SubscriptionTokens uint64         `json:"subscription_tokens"`
	UnknownPricingRows uint64         `json:"unknown_pricing_rows"`
	ThreadsScanned     int            `json:"threads_scanned"`
	ByProvider         []UsageRow     `json:"by_provider"`
	ByModel            []UsageRow     `json:"by_model"`
	Daily              []DailyUsage   `json:"daily"`
	Previous           *UsageCounts   `json:"previous"`
	ByProject          []ProjectUsage `json:"by_project"`
	ByRun              []RunUsage     `json:"by_run"`
	UnindexedThreads   int            `json:"unindexed_threads"`
	// ConfigError is set when the root's config did not load in time: usage
	// without a recorded model is then unattributed (provider "").
	ConfigError *string `json:"config_error"`
}

// UsageRow is one provider or model row.
type UsageRow struct {
	Provider     string  `json:"provider"`
	Model        *string `json:"model"`
	Requests     uint64  `json:"requests"`
	Tokens       uint64  `json:"tokens"`
	CostUSD      float64 `json:"cost_usd"`
	Subscription bool    `json:"subscription"`
	Estimated    bool    `json:"estimated"`
}

// ProjectUsage is one project's usage; Project is nil when unknown.
type ProjectUsage struct {
	Project *string `json:"project"`
	Threads int     `json:"threads"`
	Tokens  uint64  `json:"tokens"`
}

// RunUsage is one run kind's usage.
type RunUsage struct {
	Kind    string  `json:"kind"`
	Name    *string `json:"name"`
	Threads int     `json:"threads"`
	Tokens  uint64  `json:"tokens"`
}

// UsageCounts are request and token counts for the daily chart.
type UsageCounts struct {
	Requests         uint64 `json:"requests"`
	Tokens           uint64 `json:"tokens"`
	FreshInputTokens uint64 `json:"fresh_input_tokens"`
	OutputTokens     uint64 `json:"output_tokens"`
}

// DailyUsage is one UTC day's usage; Day counts days since the Unix epoch.
// The engine sends every day of the window, idle days with zero counts.
type DailyUsage struct {
	Day int32 `json:"day"`
	UsageCounts
	ByProvider []DailyProviderUsage `json:"by_provider"`
}

// DailyProviderUsage is one provider's usage on one day.
type DailyProviderUsage struct {
	Provider string `json:"provider"`
	UsageCounts
}

// Workspaces is the `workspaces` view.
type Workspaces struct {
	Workspaces []Workspace `json:"workspaces"`
	// Global is the global config file on its own; nil from a service
	// built before it.
	Global *GlobalConfig `json:"global"`
}

// GlobalConfig is the global config file's own settings.
type GlobalConfig struct {
	Path     string    `json:"path"`
	Settings []Setting `json:"settings"`
	Error    *string   `json:"error"`
}

// Workspace is one workspace's settings with provenance.
type Workspace struct {
	Name            string    `json:"name"`
	Root            string    `json:"root"`
	Current         bool      `json:"current"`
	Error           *string   `json:"error"`
	HasOverlay      bool      `json:"has_overlay"`
	OverlayIsGlobal bool      `json:"overlay_is_global"`
	OverlayPath     string    `json:"overlay_path"`
	Settings        []Setting `json:"settings"`
}

// Setting is one setting with the layer that supplied it.
type Setting struct {
	Group           string          `json:"group"`
	Key             string          `json:"key"`
	Label           string          `json:"label"`
	Value           json.RawMessage `json:"value"`
	Source          SettingSource   `json:"source"`
	InheritedValue  json.RawMessage `json:"inherited_value"`
	InheritedSource *SettingSource  `json:"inherited_source"`
	// SetHere is whether the scope's own file sets the value: what a reset
	// there removes. Nil from a service built before it: unknown.
	SetHere    *bool           `json:"set_here"`
	ResolvesTo json.RawMessage `json:"resolves_to"`
	// Kind is how the setting is edited: chat, transcription, speech,
	// toggle, or modes.
	Kind string `json:"kind"`
	// Modes are the effective modes of the `model_modes` setting.
	Modes []ModeView `json:"modes"`
}

// ModeView is one `[[model_modes]]` entry.
type ModeView struct {
	Name         string   `json:"name"`
	Description  string   `json:"description"`
	Primary      string   `json:"primary"`
	Thinking     string   `json:"thinking"`
	Alternatives []string `json:"alternatives"`
}

// Picker is the catalog model picker (`zdx helper`, kind picker): the
// models with the spec per thinking level, and the configured modes.
type Picker struct {
	ConfigError *string       `json:"config_error"`
	Models      []PickerModel `json:"models"`
	Modes       []PickerMode  `json:"modes"`
}

// PickerModel is one picker model; Specs is empty for a model without
// thinking levels.
type PickerModel struct {
	ID    string            `json:"id"`
	Name  string            `json:"name"`
	Specs map[string]string `json:"specs"`
}

// PickerMode is a configured mode and its `mode:<name>` reference.
type PickerMode struct {
	Name string `json:"name"`
	Ref  string `json:"ref"`
}

// ChangeOutcome is `zdx config set-setting|reset-setting --json`.
type ChangeOutcome struct {
	Key     string   `json:"key"`
	File    string   `json:"file"`
	DryRun  bool     `json:"dry_run"`
	Changed bool     `json:"changed"`
	Reach   Reach    `json:"reach"`
	Setting *Setting `json:"setting"`
	// LostModeRefs are the `mode:<name>` values a mode list change leaves
	// without their mode (Rust reports them; empty for other keys).
	LostModeRefs []LostModeRef `json:"lost_mode_refs"`
}

// LostModeRef is one value that names a mode the change removes.
type LostModeRef struct {
	Key        string   `json:"key"`
	Value      string   `json:"value"`
	SetIn      string   `json:"set_in"`
	Workspaces []string `json:"workspaces"`
}

// Reach is which workspaces read a file's value for a key.
type Reach struct {
	Reads []string `json:"reads"`
	Skips []struct {
		Workspace string `json:"workspace"`
		By        string `json:"by"`
	} `json:"skips"`
	Unknown []string `json:"unknown"`
}

// SettingSource names a config layer.
type SettingSource struct {
	Label string  `json:"label"`
	Layer string  `json:"layer"`
	Path  *string `json:"path"`
}

// ServiceStatus pairs the launchd report with the on-demand Eval status.
type ServiceStatus struct {
	Services      []ServiceState    `json:"services"`
	QueuedRestart json.RawMessage   `json:"queued_restart"`
	Eval          service.EvalState `json:"-"`
}

// ServiceState is one launchd service.
type ServiceState struct {
	Service    string  `json:"service"`
	Label      string  `json:"label"`
	Installed  bool    `json:"installed"`
	Status     string  `json:"status"`
	PID        *uint32 `json:"pid"`
	UptimeSecs *uint64 `json:"uptime_secs"`
}

// SchedulerJobs is `zdx jobs list --scheduler --json` (the Go jobs program): jobs
// resolved the way the scheduled scheduler resolves them.
type SchedulerJobs struct {
	Scheduler SchedulerContextState `json:"scheduler"`
	Jobs      []JobOverview         `json:"jobs"`
	Error     *string               `json:"error"`
}

// SchedulerContextState is `available` with a context or `unavailable` with
// a reason.
type SchedulerContextState struct {
	Status  string            `json:"status"`
	Reason  *string           `json:"reason,omitempty"`
	Context *SchedulerContext `json:"context,omitempty"`
}

// SchedulerContext is the root and config the scheduler resolves jobs with.
type SchedulerContext struct {
	Source    string  `json:"source"`
	Root      string  `json:"root"`
	ConfigDir string  `json:"config_dir"`
	PID       *uint32 `json:"pid"`
	StartedAt *string `json:"started_at"`
	Note      *string `json:"note"`
}

// JobOverview is jobs::JobOverview.
type JobOverview struct {
	Name          string          `json:"name"`
	Path          string          `json:"path"`
	Schedule      *JobSchedule    `json:"schedule"`
	GraceSecs     *uint32         `json:"grace_secs"`
	Status        string          `json:"status"`
	NextRunAt     *string         `json:"next_run_at"`
	LastRun       *LastRun        `json:"last_run"`
	DeclaredRoot  *string         `json:"declared_root"`
	DeclaredModel *string         `json:"declared_model"`
	Subagent      *string         `json:"subagent"`
	TimeoutSecs   *uint32         `json:"timeout_secs"`
	MaxRetries    uint32          `json:"max_retries"`
	Settings      *JobRunSettings `json:"settings"`
	Error         *string         `json:"error"`
}

// JobRunSettings is the resolved root and model of a job.
type JobRunSettings struct {
	Root     ResolvedRoot  `json:"root"`
	Model    ResolvedModel `json:"model"`
	Subagent *string       `json:"subagent"`
}

// ResolvedRoot is the root a job runs in and where it came from.
type ResolvedRoot struct {
	Path   string `json:"path"`
	Origin string `json:"origin"`
}

// ResolvedModel is the model a job runs with and where it came from.
type ResolvedModel struct {
	Spec           string  `json:"spec"`
	Provider       string  `json:"provider"`
	Account        *string `json:"account"`
	Model          string  `json:"model"`
	Thinking       string  `json:"thinking"`
	Origin         string  `json:"origin"`
	ThinkingOrigin string  `json:"thinking_origin"`
}

// Trajectory is `thread_trajectory` (core::thread_trajectory
// ThreadTrajectoryReport): client-observed spans per turn. Every number is
// computed in Rust; nil means unknown.
type Trajectory struct {
	SourceEventCount int                    `json:"source_event_count"`
	ObservedAt       string                 `json:"observed_at"`
	Turns            []TrajectoryTurn       `json:"turns"`
	Bottlenecks      []TrajectoryBottleneck `json:"bottlenecks"`
	Measured         int                    `json:"measured"`
	Total            int                    `json:"total"`
	Exact            int                    `json:"exact"`
	ActiveWallMS     *uint64                `json:"active_wall_ms"`
	SpanWorkMS       *uint64                `json:"span_work_ms"`
	ConcurrentWorkMS *uint64                `json:"concurrent_work_ms"`
	HasUnavailable   bool                   `json:"has_unavailable"`
}

// TrajectoryTurn is one user turn.
type TrajectoryTurn struct {
	Index            int              `json:"index"`
	Input            *TrajectoryInput `json:"input"`
	Spans            []TrajectorySpan `json:"spans"`
	Timing           string           `json:"timing"` // exact, partial, legacy
	Measured         int              `json:"measured"`
	Total            int              `json:"total"`
	ElapsedMS        *uint64          `json:"elapsed_ms"`
	ActiveWallMS     *uint64          `json:"active_wall_ms"`
	SpanWorkMS       *uint64          `json:"span_work_ms"`
	ConcurrentWorkMS *uint64          `json:"concurrent_work_ms"`
	ModelTracks      int              `json:"model_tracks"`
	ToolTracks       int              `json:"tool_tracks"`
}

// TrajectoryInput is the message that started a turn.
type TrajectoryInput struct {
	Sequence int    `json:"sequence"`
	Ts       string `json:"ts"`
	Text     string `json:"text"`
}

// TrajectorySpan is one model request or tool call.
type TrajectorySpan struct {
	Key          string  `json:"key"`
	Kind         string  `json:"kind"` // input, model, tool
	Lane         string  `json:"lane"`
	Turn         int     `json:"turn"`
	Sequence     int     `json:"sequence"`
	ToolUseID    *string `json:"tool_use_id"`
	Label        string  `json:"label"`
	Detail       string  `json:"detail"`
	Status       string  `json:"status"` // ok, failed, running, unknown
	Timing       string  `json:"timing"` // exact, duration, unavailable
	StartedAt    *string `json:"started_at"`
	CompletedAt  *string `json:"completed_at"`
	DurationMS   *uint64 `json:"duration_ms"`
	WallMS       *uint64 `json:"wall_ms"`
	Track        int     `json:"track"`
	Model        *string `json:"model"`
	Provider     *string `json:"provider"`
	TTFTMS       *uint64 `json:"ttft_ms"`
	InputTokens  *uint64 `json:"input_tokens"`
	OutputTokens *uint64 `json:"output_tokens"`
}

// TrajectoryBottleneck is one of the longest measured spans.
type TrajectoryBottleneck struct {
	Key        string `json:"key"`
	Kind       string `json:"kind"`
	Turn       int    `json:"turn"`
	Label      string `json:"label"`
	Detail     string `json:"detail"`
	Status     string `json:"status"`
	Timing     string `json:"timing"`
	DurationMS uint64 `json:"duration_ms"`
}
