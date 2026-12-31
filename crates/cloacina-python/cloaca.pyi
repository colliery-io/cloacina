"""Type stubs of the `cloaca` extension module (CLOACINA-T-1584).

The Rust code of the extension uses PyO3. These stubs give its public
names to type checkers and editors. The test `test_scenario_35_type_stubs.py`
compares them with the built module (mypy `stubtest`).
"""

from typing import Any, Callable, Literal, TypeVar, final, overload

from typing_extensions import Self

_F = TypeVar("_F", bound=Callable[..., Any])
_T = TypeVar("_T")

# A trigger rule: a dict that the rule builders give, in the canonical
# `TriggerRule` JSON form.
_Rule = dict[str, Any]

__all__ = [
    "Context",
    "task",
    "TaskHandle",
    "TaskDecorator",
    "constructor",
    "context_value",
    "task_success",
    "task_failed",
    "task_skipped",
    "all_of",
    "any_of",
    "none_of",
    "always",
    "trigger",
    "TriggerResult",
    "TriggerDecorator",
    "reactor",
    "ReactorSubscription",
    "workflow",
    "WorkflowBuilder",
    "Workflow",
    "register_workflow_constructor",
    "WorkflowParamsDecorator",
    "workflow_params",
    "WorkflowSecretsDecorator",
    "workflow_secrets",
    "boundary_schema",
    "TaskNamespace",
    "WorkflowContext",
    "RetryPolicy",
    "RetryPolicyBuilder",
    "BackoffStrategy",
    "RetryCondition",
    "ComputationGraphBuilder",
    "node",
    "passthrough_accumulator",
    "stream_accumulator",
    "polling_accumulator",
    "batch_accumulator",
    "state_accumulator",
    "var",
    "var_or",
    "DefaultRunner",
    "WorkflowResult",
    "TaskResult",
    "DefaultRunnerConfig",
    "_shutdown_all_runners",
    "DatabaseAdmin",
    "TenantConfig",
    "TenantCredentials",
]

# ── Context ──────────────────────────────────────────────────────────────────

@final
class Context:
    """The context of a workflow: a map from string keys to JSON values."""

    def __new__(cls, data: dict[str, Any] | None = None) -> Self: ...
    @property
    def attempt(self) -> int | None:
        """The attempt number of the running task. `None` outside a task."""
    def get(self, key: str, default: Any = None) -> Any:
        """Gives the value of `key`, or `default` when the key is not there."""
    def set(self, key: str, value: Any) -> None:
        """Sets a value. It inserts a new key or updates a key."""
    def update(self, key: str, value: Any) -> None:
        """Updates the value of a key. A key that is not there raises `KeyError`."""
    def insert(self, key: str, value: Any) -> None:
        """Inserts a new key. A key that is there raises `ValueError`."""
    def remove(self, key: str) -> Any | None:
        """Removes a key and gives its value, or `None` when the key is not there."""
    def to_dict(self) -> dict[str, Any]:
        """Gives the context as a Python dict."""
    def update_from_dict(self, data: dict[str, Any]) -> None:
        """Sets each key of a Python dict in the context."""
    def to_json(self) -> str:
        """Writes the context as a JSON string."""
    @staticmethod
    def from_json(json_str: str) -> Context:
        """Creates a context from a JSON string."""
    def secret(self, name: str) -> dict[str, str]:
        """Reads a resolved secret by name, and gives a dict of its fields."""
    def secret_field(self, name: str, field: str) -> str:
        """Reads one field of a named secret."""
    def __len__(self) -> int: ...
    def __contains__(self, key: str, /) -> bool: ...  # type: ignore[override]
    def __getitem__(self, key: str, /) -> Any: ...
    def __setitem__(self, key: str, value: Any, /) -> None: ...
    def __delitem__(self, key: str, /) -> None: ...

# ── Tasks ────────────────────────────────────────────────────────────────────

@final
class TaskHandle:
    """The handle of a running task. It gives `defer_until`."""

    def defer_until(
        self, condition: Callable[[], bool], poll_interval_ms: int = 1000
    ) -> None:
        """Releases the concurrency slot while it polls `condition`.

        The method calls `condition` every `poll_interval_ms` milliseconds
        until it gives True.
        """
    def is_slot_held(self) -> bool:
        """Gives True when the handle holds a concurrency slot now."""

@final
class TaskDecorator:
    """The decorator that `cloaca.task(...)` gives. It holds the task settings."""

    def __call__(self, func: _F) -> _F:
        """Registers `func` as a task of the current workflow, and gives it back."""

def task(
    *,
    id: str | None = None,
    dependencies: list[str | Callable[..., Any]] | None = None,
    retry: RetryPolicy | None = None,
    retry_attempts: int | None = None,
    retry_backoff: str | None = None,
    retry_delay_ms: int | None = None,
    retry_max_delay_ms: int | None = None,
    retry_condition: str | None = None,
    retry_jitter: bool | None = None,
    on_success: Callable[..., Any] | None = None,
    on_failure: Callable[..., Any] | None = None,
    invokes: Any = None,
    post_invocation: Any = None,
    trigger_rules: _Rule | None = None,
    timeout_seconds: int | None = None,
    pool: str | None = None,
    cpu: Any = None,
    memory: Any = None,
    inline: bool = False,
    priority: int | None = None,
) -> TaskDecorator:
    """The `@cloaca.task(...)` decorator.

    Give either `retry` or the `retry_*` keywords, not both.
    """

def constructor(
    id: str,
    from_: str,
    constructor: str,
    config: dict[str, Any] | None = None,
    grants: dict[str, Any] | None = None,
    dependencies: list[Any] | None = None,
    runtime: str | None = None,
) -> None:
    """Adds a member of a constructor provider of a package to the current workflow."""

# ── Trigger rules ────────────────────────────────────────────────────────────

def context_value(key: str, operator: str, value: Any) -> _Rule:
    """A context-value condition: `context_value("key", "Equals", value)`."""

def task_success(task_name: str) -> _Rule:
    """A condition that is true when the task has the state Completed."""

def task_failed(task_name: str) -> _Rule:
    """A condition that is true when the task has the state Failed."""

def task_skipped(task_name: str) -> _Rule:
    """A condition that is true when the task has the state Skipped."""

def all_of(*conditions: _Rule) -> _Rule:
    """Run only if ALL conditions are true."""

def any_of(*conditions: _Rule) -> _Rule:
    """Run if ANY condition is true."""

def none_of(*conditions: _Rule) -> _Rule:
    """Run only if NO condition is true."""

def always() -> _Rule:
    """The default rule: always run."""

# ── Triggers and reactors ────────────────────────────────────────────────────

@final
class TriggerResult:
    """The result of a trigger poll: fire or skip."""

    @staticmethod
    def skip(**kwargs: Any) -> TriggerResult:
        """A result that does not start the workflow."""
    @staticmethod
    def fire(context: Context | None = None, **kwargs: Any) -> TriggerResult:
        """A result that starts the workflow, with an optional context."""
    def is_fire_result(self) -> bool:
        """Gives True for a Fire result."""
    def is_skip_result(self) -> bool:
        """Gives True for a Skip result."""

@final
class TriggerDecorator:
    """The decorator that `cloaca.trigger(...)` gives."""

    def __call__(self, func: _F) -> _F:
        """Registers the trigger with `func`, and gives `func` back."""

def trigger(
    *,
    name: str | None = None,
    on: str | None = None,
    poll_interval: str | None = None,
    cron: str | None = None,
    timezone: str | None = None,
    allow_concurrent: bool = False,
    catchup: str | None = None,
    max_active_runs: int | None = None,
    from_: str | None = None,
    constructor: str | None = None,
    config: dict[str, Any] | None = None,
    grants: dict[str, Any] | None = None,
    runtime: str | None = None,
    poll_timeout: str | None = None,
) -> TriggerDecorator:
    """Makes the `@cloaca.trigger(...)` decorator."""

@final
class ReactorSubscription:
    """A subscription of the workflow of a package to a reactor."""

    @property
    def reactor(self) -> str:
        """The name of the reactor."""
    @property
    def when(self) -> str | None:
        """The CEL condition, or `None`."""

@overload
def reactor(reactor: str, /, *, when: str | None = None) -> ReactorSubscription: ...
@overload
def reactor(
    *,
    name: str,
    accumulators: list[str],
    mode: str | None = None,
    from_: str | None = None,
    constructor: str | None = None,
    config: dict[str, Any] | None = None,
    grants: dict[str, Any] | None = None,
    runtime: str | None = None,
) -> Callable[[_T], _T]: ...

# ── Workflows ────────────────────────────────────────────────────────────────

def workflow(*, triggers: list[ReactorSubscription]) -> None:
    """Names the reactors that start the workflow of a package."""

@final
class Workflow:
    """A built workflow."""

    @property
    def name(self) -> str:
        """The name of the workflow."""
    @property
    def description(self) -> str:
        """The description of the workflow."""
    @property
    def version(self) -> str:
        """The version of the workflow."""
    def topological_sort(self) -> list[str]:
        """Gives the tasks in topological order."""
    def get_execution_levels(self) -> list[list[str]]:
        """Gives the execution levels. The tasks of one level can run in parallel."""
    def get_roots(self) -> list[str]:
        """Gives the root tasks: the tasks with no dependencies."""
    def get_leaves(self) -> list[str]:
        """Gives the leaf tasks: the tasks that no other task depends on."""
    def validate(self) -> None:
        """Validates the workflow. A validation error raises `ValueError`."""

@final
class WorkflowBuilder:
    """Builds a workflow. Use it as a `with` block around the task decorators."""

    def __new__(
        cls,
        name: str,
        *,
        tenant: str | None = None,
        package: str | None = None,
        workflow: str | None = None,
    ) -> Self: ...
    def description(self, description: str) -> None:
        """Sets the description of the workflow."""
    def priority(self, priority: int) -> None:
        """Sets the priority: from 0 (the highest) to 10. The default is 5."""
    def tag(self, key: str, value: str) -> None:
        """Adds a tag to the workflow."""
    def add_task(self, task: str | Callable[..., Any]) -> None:
        """Adds a task to the workflow, by task ID or by function reference."""
    def build(self) -> Workflow:
        """Builds the workflow. A build error raises `ValueError`."""
    def __enter__(self) -> WorkflowBuilder: ...
    def __exit__(self, exc_type: Any, _exc_value: Any, _traceback: Any) -> Literal[False]: ...

def register_workflow_constructor(name: str, constructor: Callable[[], Any]) -> None:
    """Registers a workflow constructor function in the current runtime."""

@final
class WorkflowParamsDecorator:
    """The pass-through decorator that `workflow_params` gives."""

    def __call__(self, obj: _T) -> _T: ...

def workflow_params(**_kwargs: Any) -> WorkflowParamsDecorator:
    """Declares the parameters of a workflow: `name=type` or `name=(type, default)`."""

@final
class WorkflowSecretsDecorator:
    """The pass-through decorator that `workflow_secrets` gives."""

    def __call__(self, obj: _T) -> _T: ...

def workflow_secrets(*_args: str) -> WorkflowSecretsDecorator:
    """Declares the names of the secrets that a workflow reads."""

def boundary_schema(**_kwargs: Any) -> Callable[[_T], _T]:
    """Declares the typed shape of the boundary of a graph: `field=type`."""

# ── Namespaces ───────────────────────────────────────────────────────────────

@final
class TaskNamespace:
    """The full name of a task: tenant, package, workflow and task."""

    def __new__(
        cls, tenant_id: str, package_name: str, workflow_id: str, task_id: str
    ) -> Self: ...
    @staticmethod
    def from_string(namespace_str: str) -> TaskNamespace:
        """Reads a namespace from its string form."""
    @property
    def tenant_id(self) -> str:
        """The tenant ID."""
    @property
    def package_name(self) -> str:
        """The package name."""
    @property
    def workflow_id(self) -> str:
        """The workflow ID."""
    @property
    def task_id(self) -> str:
        """The task ID."""
    def parent(self) -> TaskNamespace:
        """Gives the parent namespace, with an empty `task_id`."""
    def is_child_of(self, parent: TaskNamespace) -> bool:
        """Gives True when this namespace is a task of the workflow namespace `parent`."""
    def is_sibling_of(self, other: TaskNamespace) -> bool:
        """Gives True when the two namespaces are different tasks of the same workflow."""
    def __eq__(self, value: object, /) -> bool: ...
    def __hash__(self) -> int: ...

@final
class WorkflowContext:
    """The namespaces of the tasks of one Python workflow."""

    def __new__(cls, tenant_id: str, package_name: str, workflow_id: str) -> Self: ...
    @property
    def tenant_id(self) -> str:
        """The tenant ID."""
    @property
    def package_name(self) -> str:
        """The package name."""
    @property
    def workflow_id(self) -> str:
        """The workflow ID."""
    def task_namespace(self, task_id: str) -> TaskNamespace:
        """Gives the `TaskNamespace` of a task in this workflow context."""
    def resolve_dependency(self, task_name: str) -> TaskNamespace:
        """Gives the full `TaskNamespace` of a dependency task name."""
    def workflow_namespace(self) -> TaskNamespace:
        """Gives the workflow namespace, with an empty `task_id`."""
    def contains_namespace(self, namespace: TaskNamespace) -> bool:
        """Gives True when the namespace is in this workflow context."""
    def __eq__(self, value: object, /) -> bool: ...

# ── Retry ────────────────────────────────────────────────────────────────────

@final
class RetryPolicy:
    """The retry policy of a task."""

    @staticmethod
    def builder() -> RetryPolicyBuilder:
        """Gives a `RetryPolicyBuilder` with the default values."""
    @staticmethod
    def default() -> RetryPolicy:
        """Gives the default retry policy."""
    def should_retry(self, attempt: int, _error_type: str) -> bool:
        """Gives True when `attempt` is less than `max_attempts`."""
    def calculate_delay(self, attempt: int) -> float:
        """Gives the delay before the given attempt, in seconds."""
    @property
    def max_attempts(self) -> int:
        """The maximum number of attempts."""
    @property
    def initial_delay(self) -> float:
        """The initial delay, in seconds."""
    @property
    def max_delay(self) -> float:
        """The maximum delay, in seconds."""
    @property
    def with_jitter(self) -> bool:
        """True when jitter is on."""

@final
class RetryPolicyBuilder:
    """Makes a `RetryPolicy`. Each method gives a new `RetryPolicyBuilder`."""

    def max_attempts(self, attempts: int) -> RetryPolicyBuilder:
        """Sets the maximum number of retry attempts."""
    def initial_delay(self, delay_seconds: float) -> RetryPolicyBuilder:
        """Sets the initial delay, in seconds."""
    def max_delay(self, delay_seconds: float) -> RetryPolicyBuilder:
        """Sets the maximum delay, in seconds."""
    def backoff_strategy(self, strategy: BackoffStrategy) -> RetryPolicyBuilder:
        """Sets the backoff strategy."""
    def retry_condition(self, condition: RetryCondition) -> RetryPolicyBuilder:
        """Sets the retry condition."""
    def with_jitter(self, jitter: bool) -> RetryPolicyBuilder:
        """Turns jitter on or off."""
    def build(self) -> RetryPolicy:
        """Builds the `RetryPolicy`."""

@final
class BackoffStrategy:
    """How the delay between attempts grows."""

    @staticmethod
    def fixed() -> BackoffStrategy:
        """A strategy with a fixed delay."""
    @staticmethod
    def linear(multiplier: float) -> BackoffStrategy:
        """A linear backoff strategy."""
    @staticmethod
    def exponential(base: float, multiplier: float | None = None) -> BackoffStrategy:
        """An exponential backoff strategy."""

@final
class RetryCondition:
    """The errors that start a retry."""

    @staticmethod
    def never() -> RetryCondition:
        """Never retry."""
    @staticmethod
    def transient_only() -> RetryCondition:
        """Retry only on transient errors."""
    @staticmethod
    def all_errors() -> RetryCondition:
        """Retry on each error."""
    @staticmethod
    def error_pattern(patterns: list[str]) -> RetryCondition:
        """Retry on errors that match the given patterns."""

# ── Computation graphs ───────────────────────────────────────────────────────

@final
class ComputationGraphBuilder:
    """Declares a computation graph. Use it as a `with` block around `@cloaca.node`."""

    def __new__(
        cls,
        name: str,
        *,
        graph: dict[str, Any],
        reactor: Any = None,
        react: Any = None,
    ) -> Self: ...
    @property
    def NAME(self) -> str:
        """The declared name of the graph."""
    def execute(self, inputs: dict[str, Any]) -> Any:
        """Runs the graph on `inputs`, a dict from each source name to its data.

        It gives the output of the last terminal node, or `None`.
        """
    def __enter__(self) -> ComputationGraphBuilder: ...
    def __exit__(self, _exc_type: Any, _exc_value: Any, _traceback: Any) -> Literal[False]: ...

def node(func: _F) -> _F:
    """The `@cloaca.node` decorator."""

def passthrough_accumulator(func: _F) -> _F:
    """The `@cloaca.passthrough_accumulator` decorator."""

def stream_accumulator(
    *,
    type: str,
    topic: str,
    group: str | None = None,
    provider: str | None = None,
    constructor: str | None = None,
) -> Callable[[_F], _F]:
    """Makes the `@cloaca.stream_accumulator(type=..., topic=...)` decorator."""

def polling_accumulator(*, interval: str) -> Callable[[_F], _F]:
    """Makes the `@cloaca.polling_accumulator(interval=...)` decorator."""

def batch_accumulator(
    *, flush_interval: str, max_buffer_size: int | None = None
) -> Callable[[_F], _F]:
    """Makes the `@cloaca.batch_accumulator(flush_interval=...)` decorator."""

def state_accumulator(*, capacity: int) -> Callable[[_F], _F]:
    """Makes the `@cloaca.state_accumulator(capacity=N)` decorator."""

# ── Variables ────────────────────────────────────────────────────────────────

def var(name: str) -> str:
    """Reads the environment variable `CLOACINA_VAR_{NAME}`. A missing variable raises `KeyError`."""

def var_or(name: str, default: str) -> str:
    """Reads the environment variable `CLOACINA_VAR_{NAME}`, or gives `default`."""

# ── Runner ───────────────────────────────────────────────────────────────────

@final
class TaskResult:
    """The result of one task of a workflow execution."""

    @property
    def task_name(self) -> str:
        """The full name of the task: tenant, package, workflow and task id."""
    @property
    def status(self) -> str:
        """The status of the task."""
    @property
    def start_time(self) -> str | None:
        """The start time of the last attempt, as text, or `None`."""
    @property
    def end_time(self) -> str | None:
        """The end time, as text, or `None`."""
    @property
    def attempt_count(self) -> int:
        """The number of attempts of the task."""
    @property
    def error_message(self) -> str | None:
        """The error message, or `None`."""

@final
class WorkflowResult:
    """The result of a workflow execution."""

    @property
    def execution_id(self) -> str:
        """The id of the execution, a UUID string."""
    @property
    def task_results(self) -> list[TaskResult]:
        """The result of each task of the execution."""
    @property
    def status(self) -> str:
        """The status of the execution."""
    @property
    def start_time(self) -> str:
        """The start time, as text."""
    @property
    def end_time(self) -> str | None:
        """The end time, as text, or `None`."""
    @property
    def final_context(self) -> Context:
        """The context at the end of the execution."""
    @property
    def error_message(self) -> str | None:
        """The error message, or `None`."""

@final
class DefaultRunnerConfig:
    """The settings of a `DefaultRunner`. A value that you do not give keeps its default."""

    def __new__(
        cls,
        max_concurrent_tasks: int | None = None,
        scheduler_poll_interval_ms: int | None = None,
        task_timeout_seconds: int | None = None,
        workflow_timeout_seconds: int | None = None,
        db_pool_size: int | None = None,
        enable_recovery: bool | None = None,
        enable_cron_scheduling: bool | None = None,
        cron_poll_interval_seconds: int | None = None,
        cron_max_catchup_executions: int | None = None,
        cron_enable_recovery: bool | None = None,
        cron_recovery_interval_seconds: int | None = None,
        cron_lost_threshold_minutes: int | None = None,
        cron_max_recovery_age_seconds: int | None = None,
        cron_max_recovery_attempts: int | None = None,
    ) -> Self: ...
    @staticmethod
    def default() -> DefaultRunnerConfig:
        """Gives the default settings."""
    def to_dict(self) -> dict[str, Any]:
        """Gives the settings as a dict."""
    max_concurrent_tasks: int
    scheduler_poll_interval_ms: int
    task_timeout_seconds: int
    workflow_timeout_seconds: int | None
    db_pool_size: int
    enable_recovery: bool
    enable_cron_scheduling: bool
    cron_poll_interval_seconds: int
    cron_max_catchup_executions: int
    cron_enable_recovery: bool
    cron_recovery_interval_seconds: int
    cron_lost_threshold_minutes: int
    cron_max_recovery_age_seconds: int
    cron_max_recovery_attempts: int

@final
class DefaultRunner:
    """Runs workflows in this process, on a database."""

    def __new__(cls, database_url: str) -> Self: ...
    @staticmethod
    def with_config(database_url: str, config: DefaultRunnerConfig) -> DefaultRunner:
        """Makes a runner with the given settings."""
    @staticmethod
    def with_schema(database_url: str, schema: str) -> DefaultRunner:
        """Makes a runner on the PostgreSQL schema of one tenant."""
    def execute(self, workflow_name: str, context: Context) -> WorkflowResult:
        """Runs the workflow `workflow_name` with `context`, and waits for the result."""
    def get_execution_result(self, execution_id: str) -> WorkflowResult:
        """Reads the result of the execution `execution_id`. It does not wait for its end."""
    def shutdown(self) -> None:
        """Shuts down the runner and releases its resources."""
    def register_workflow_instance(
        self,
        workflow_name: str,
        instance_name: str,
        cron_expression: str,
        timezone: str,
        params: Context,
    ) -> str:
        """Registers a named cron instance of a workflow, and gives its ID."""
    def register_cron_workflow(
        self,
        workflow_name: str,
        cron_expression: str,
        timezone: str,
        catchup_policy: str | None = None,
        max_active_runs: int | None = None,
    ) -> str:
        """Registers a cron schedule for a workflow, and gives its ID."""
    def list_cron_schedules(
        self,
        enabled_only: bool | None = None,
        limit: int | None = None,
        offset: int | None = None,
    ) -> list[dict[str, Any]]:
        """Lists the cron schedules."""
    def set_cron_schedule_enabled(self, schedule_id: str, enabled: bool) -> None:
        """Enables or disables a cron schedule."""
    def delete_cron_schedule(self, schedule_id: str) -> None:
        """Deletes a cron schedule."""
    def get_cron_schedule(self, schedule_id: str) -> dict[str, Any]:
        """Gives the details of one cron schedule."""
    def update_cron_schedule(
        self, schedule_id: str, cron_expression: str, timezone: str
    ) -> None:
        """Changes the expression and the timezone of a cron schedule."""
    def get_cron_execution_history(
        self, schedule_id: str, limit: int | None = None, offset: int | None = None
    ) -> list[dict[str, Any]]:
        """Gives the execution history of one cron schedule."""
    def get_cron_execution_stats(self, since: str) -> dict[str, Any]:
        """Gives the execution statistics of the cron schedules."""
    def list_trigger_schedules(
        self,
        enabled_only: bool | None = None,
        limit: int | None = None,
        offset: int | None = None,
    ) -> list[dict[str, Any]]:
        """Lists the trigger schedules."""
    def get_trigger_schedule(self, trigger_name: str) -> dict[str, Any] | None:
        """Gives the details of one trigger schedule, or `None`."""
    def set_trigger_enabled(self, trigger_name: str, enabled: bool) -> None:
        """Enables or disables a trigger."""
    def get_trigger_execution_history(
        self, trigger_name: str, limit: int | None = None, offset: int | None = None
    ) -> list[dict[str, Any]]:
        """Gives the execution history of one trigger."""
    def subscribe_workflow_to_reactor(
        self,
        reactor: str,
        workflow: str,
        tenant: str | None = None,
        *,
        when: str | None = None,
    ) -> str:
        """Subscribes a workflow to the fires of a reactor."""
    def unsubscribe_workflow_from_reactor(
        self, reactor: str, workflow: str, tenant: str | None = None
    ) -> bool:
        """Removes the subscription of a workflow to a reactor."""
    def list_reactor_subscriptions(
        self, tenant: str | None = None
    ) -> list[dict[str, Any]]:
        """Lists the enabled reactor subscriptions of a tenant."""
    def __enter__(self) -> DefaultRunner: ...
    def __exit__(self, _exc_type: Any, _exc_value: Any, _traceback: Any) -> Literal[False]: ...

def _shutdown_all_runners() -> None:
    """Shuts down each live runner."""

# ── Admin (only in a wheel with the `postgres` feature) ──────────────────────

@final
class TenantConfig:
    """The settings of a new tenant."""

    def __new__(
        cls, schema_name: str, username: str, password: str | None = None
    ) -> Self: ...
    @property
    def schema_name(self) -> str:
        """The schema name of the tenant."""
    @property
    def username(self) -> str:
        """The database user of the tenant."""
    @property
    def password(self) -> str:
        """The password of the database user."""

@final
class TenantCredentials:
    """The credentials of a tenant that `DatabaseAdmin.create_tenant` made."""

    @property
    def username(self) -> str:
        """The database user of the tenant."""
    @property
    def password(self) -> str:
        """The password of the database user."""
    @property
    def schema_name(self) -> str:
        """The schema name of the tenant."""
    @property
    def connection_string(self) -> str:
        """The connection string of the tenant."""

@final
class DatabaseAdmin:
    """Makes and removes tenants on a PostgreSQL database."""

    def __new__(cls, database_url: str) -> Self: ...
    def create_tenant(self, config: TenantConfig) -> TenantCredentials:
        """Makes the schema and the user of a tenant."""
    def remove_tenant(self, schema_name: str, username: str) -> None:
        """Removes the schema and the user of a tenant."""
