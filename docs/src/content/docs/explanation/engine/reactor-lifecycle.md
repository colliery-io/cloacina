---
title: "Reactor Lifecycle"
description: "How a reactor is loaded and unloaded: the two registries, the bound-subscriber guard, and why unload has two parts"
sidebar:
  order: 25
---

A reactor owns the [input cache](../../../reference/glossary/#inputcache),
evaluates its reaction criteria after each accumulator update, and fires the
graphs bound to it. This page covers how a reactor is loaded and unloaded, and
the rules that keep both steps safe.

## Declaration

A reactor is its own primitive. `#[reactor(name = "...", accumulators = [...],
criteria = ...)]` on a unit struct names it, lists its accumulators and fixes its
criteria. Each `#[computation_graph(trigger = reactor("name"), graph = ...)]`
binds a graph to that reactor by name. The reactor is loaded once; any number of
graphs, in the same package or in other packages, can bind to it.

Binding across packages is the reason for the split: a publishing package owns a
reactor, and subscriber packages bind their own graphs to it without declaring
the upstream side again.

## Two registries

A loaded reactor is recorded in two places:

1. **The graph scheduler.** `ComputationGraphScheduler` holds one running entry
   per reactor: the reactor task, the accumulator tasks, the manual-command
   channel, the subscriber map, and the endpoint-registry keys of the reactor
   (for example, the WebSocket `/v1/ws/reactor/{name}` endpoint that takes
   `{"type":"ForceFire"}`).
2. **The host runtime.** `Runtime` holds one constructor per reactor name, listed
   by `runtime.reactor_names()`. A constructor mints a fresh
   `ReactorRegistration` when one is needed. Embedded reactors get their
   constructor from `seed_from_inventory()`; packaged reactors get one from the
   reconciler, which reads FFI method 4 (`get_reactor_metadata`).

The two must agree. The load and unload steps keep them in step.

## Load

The reconciler loads reactors in step 3 of its
[pipeline](../../service/reconciler-pipeline/), for each package:

1. It reads FFI method 4 (`get_reactor_metadata`) to get the reactors of the
   package.
2. It registers a constructor in `Runtime` for each reactor name.
3. It calls `ComputationGraphScheduler::load_reactor()`, which spawns the
   reactor with its command and boundary channels, spawns the accumulators and
   connects them to the reactor, and registers the reactor name in the endpoint
   registry.
4. It records the reactor name in the state of the package, so unload knows what
   to stop.

Step 4 of the reconciler loads trigger-less graphs and step 5 loads the graphs
bound to reactors. `load_graph()` looks the reactor up by name, so the reactor
must exist first; that is why reactors load in step 3.

## Unload

Unload runs step 3 in reverse:

1. For each reactor name of the package, the reconciler calls
   `ComputationGraphScheduler::unload_reactor()`.
   - **Bound-subscriber guard.** When any graph is still bound to the reactor
     (the graphs of the package itself unload before its reactors, so this is
     a graph of another package), the call returns an error:
     `reactor 'foo' has 1 bound subscriber(s): ["bar"]; unbind them first`. The
     unload stops and the reactor stays loaded.
   - Otherwise it sends the shutdown signal, waits for the reactor task and for
     each accumulator task (5 seconds each at most), and removes the endpoint
     registry keys.
2. It removes the reactor constructor from `Runtime` with
   `Runtime::unregister_reactor(name)`.

Both parts are needed. Without the second, each reload of a package leaves the
constructor of the old reactor in `Runtime`, and a long-running process collects
one dead entry per reload.

## Unload order across packages

When package A owns reactor R and package B has a graph bound to R, an unload of
A is refused with the bound-subscriber error. The operator unloads B first (which
unbinds its graph), then A.

The reconciler does not find and unload dependent packages for you. It reports
the refusal with the list of subscribers, so the operator decides. A silent
cascade of unloads across packages would hide a configuration mistake.

## Restart is not unload

On the server, the supervisor of the graph scheduler restarts a reactor that
crashed (see [Supervision](../architecture/#supervision)). A restart keeps the
running entry (its subscribers, endpoint keys and accumulator handles) and
replaces only the parts that failed. It does not go through unload and load.

## See also

- [Reconciler pipeline](../../service/reconciler-pipeline/): the steps of a load.
- [Computation graph architecture](../architecture/): the runtime model.
- [FFI vtable reference](../../../reference/ffi-vtable/): method 4 and the
  others.
