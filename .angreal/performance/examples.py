"""performance — run the examples of examples/performance."""

import subprocess

import angreal  # type: ignore
from harness.paths import REPO_ROOT

performance = angreal.command_group(name="performance", about="run performance tests for Cloacina")

EXAMPLES = REPO_ROOT / "examples" / "performance"


def _run(example: str, *args, binary: str | None = None, capture: bool = False) -> subprocess.CompletedProcess:
    """`cargo run` of one example. `capture` gives its output to the caller;
    without it the debug output on stderr is dropped."""
    folder = EXAMPLES / example
    if not folder.exists():
        raise RuntimeError(f"the performance example {folder} is not there")
    command = ["cargo", "run", *(["--bin", binary] if binary else []), "--", *(str(arg) for arg in args)]
    if capture:
        return subprocess.run(command, cwd=folder, capture_output=True, text=True, check=False)
    return subprocess.run(command, cwd=folder, stderr=subprocess.DEVNULL, check=False)


def _run_workflows(example: str, iterations: int | None, concurrency: int | None) -> None:
    """Run one workflow example, 150 iterations with 32 at a time unless given."""
    iterations = 150 if iterations is None else iterations
    concurrency = 32 if concurrency is None else concurrency
    print(f"Running {example} performance test ({iterations} iterations, {concurrency} concurrency)")
    print("Building and running performance test (this may take a moment)...")
    code = _run(example, "--iterations", iterations, "--concurrency", concurrency).returncode
    if code != 0:
        raise RuntimeError(f"{example.capitalize()} performance test failed with return code {code}")


@performance()
@angreal.command(
    name="simple",
    about="run simple performance test",
    when_to_use=["performance benchmarking", "regression testing", "measuring baseline performance"],
    when_not_to_use=["functional testing", "development debugging", "small test runs"]
)
@angreal.argument(name="iterations", python_type="int", long="iterations", short="i", takes_value=True,  required=False, help="number of workflow iterations to execute")
@angreal.argument(name="concurrency", python_type="int", long="concurrency", short="c", takes_value=True, required=False, help="maximum number of concurrent tasks")
def performance_simple(iterations: int | None = None, concurrency: int | None = None):
    """Run the simple performance test example."""
    _run_workflows("simple", iterations, concurrency)


@performance()
@angreal.command(
    name="pipeline",
    about="run pipeline performance test",
    when_to_use=["testing pipeline performance", "benchmarking complex workflows", "measuring sequential task overhead"],
    when_not_to_use=["testing parallel execution", "simple workflow testing", "debugging functionality"]
)
@angreal.argument(name="iterations", python_type="int", long="iterations", short="i", takes_value=True, required=False, help="number of workflow iterations to execute")
@angreal.argument(name="concurrency", python_type="int", long="concurrency", short="c", takes_value=True, required=False, help="maximum number of concurrent tasks")
def performance_pipeline(iterations: int | None = None, concurrency: int | None = None):
    """Run the pipeline performance test example."""
    _run_workflows("pipeline", iterations, concurrency)


@performance()
@angreal.command(
    name="parallel",
    about="run parallel performance test",
    when_to_use=["testing parallel execution", "benchmarking concurrency", "measuring parallelization benefits"],
    when_not_to_use=["testing sequential workflows", "debugging task order", "simple performance testing"]
)
@angreal.argument(name="iterations", python_type="int", long="iterations", short="i", takes_value=True, required=False, help="number of workflow iterations to execute")
@angreal.argument(name="concurrency", python_type="int", long="concurrency", short="c", takes_value=True, required=False, help="maximum number of concurrent tasks")
def performance_parallel(iterations: int | None = None, concurrency: int | None = None):
    """Run the parallel performance test example."""
    _run_workflows("parallel", iterations, concurrency)


@performance()
@angreal.command(
    name="computation-graph-bench",
    about="run computation graph latency and throughput benchmarks",
    when_to_use=["measuring CG pipeline latency", "finding throughput ceiling", "performance regression testing"],
    when_not_to_use=["soak testing (use angreal test soak server)", "workflow performance"]
)
@angreal.argument(name="latency_duration", python_type="int", long="latency-duration", takes_value=True, required=False, help="latency test duration in seconds")
@angreal.argument(name="throughput_duration", python_type="int", long="throughput-duration", takes_value=True, required=False, help="throughput ramp duration in seconds")
def performance_computation_graph_bench(latency_duration: int | None = None, throughput_duration: int | None = None):
    """Run computation graph latency and throughput benchmarks."""
    latency_duration = 15 if latency_duration is None else latency_duration
    throughput_duration = 10 if throughput_duration is None else throughput_duration
    print(f"Running CG benchmarks (latency={latency_duration}s, throughput={throughput_duration}s)")
    code = _run(
        "computation-graph", "--latency-duration", latency_duration, "--throughput-duration", throughput_duration,
        binary="cg-bench",
    ).returncode
    if code != 0:
        raise RuntimeError(f"CG benchmark failed with return code {code}")


def _summary(title: str, failures: list[str]) -> None:
    """Print the result of a set of examples. Raises when one failed."""
    print(f"\n{'=' * 60}\n{title}\n{'=' * 60}")
    if failures:
        raise RuntimeError("Some performance tests failed:\n" + "\n".join(f"- {name}" for name in failures))
    print("SUCCESS: All performance tests passed")


@performance()
@angreal.command(
    name="all",
    about="run all performance tests",
    when_to_use=["comprehensive performance testing", "release validation", "comparing all test types"],
    when_not_to_use=["quick feedback", "development testing", "resource-constrained environments"]
)
def performance_all():
    """Run all performance tests."""
    failures = []
    for name, test in (
        ("Simple Performance Test", performance_simple),
        ("Pipeline Performance Test", performance_pipeline),
        ("Parallel Performance Test", performance_parallel),
        ("Computation Graph Benchmark", performance_computation_graph_bench),
    ):
        print(f"\n{'=' * 60}\nRunning {name}\n{'=' * 60}")
        try:
            test()
            print(f"SUCCESS: {name} completed successfully")
        except Exception as error:
            failures.append(f"{name}: {error}")
            print(f"ERROR: {name} failed with exception: {error}")
    _summary("Performance Test Summary", failures)


@performance()
@angreal.command(
    name="quick",
    about="run quick performance tests",
    when_to_use=["rapid feedback", "development testing", "sanity checks"],
    when_not_to_use=["production benchmarking", "accurate performance metrics", "release validation"]
)
def performance_quick():
    """Run quick performance tests with reduced iterations."""
    failures = []
    for example, args, binary in (
        ("simple", ("--iterations", 25, "--concurrency", 2), None),
        ("pipeline", ("--iterations", 25, "--concurrency", 2), None),
        ("parallel", ("--iterations", 20, "--concurrency", 4), None),
        ("computation-graph", ("--latency-duration", 5, "--throughput-duration", 3), "cg-bench"),
    ):
        print(f"\n{'=' * 50}\nQuick Test: {example}\n{'=' * 50}")
        done = _run(example, *args, binary=binary, capture=True)
        print(done.stdout)
        if done.stderr:
            print("STDERR:", done.stderr)
        print(f"{example}: {'PASS' if done.returncode == 0 else 'FAIL'}")
        if done.returncode != 0:
            failures.append(f"{example}: return code {done.returncode}")
    _summary("Quick Performance Test Summary", failures)
