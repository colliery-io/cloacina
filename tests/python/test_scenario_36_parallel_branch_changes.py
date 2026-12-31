"""
Test Changes in Parallel Branches (CLOACINA-T-1723)

A task changes a context key, and a parallel branch only passes the key on.
The task that joins the branches reads the change.
"""


class TestParallelBranchChanges:
    """The join task reads the change of one branch."""

    def test_change_of_one_parent_stays(self, shared_runner):
        """One parent changes the key, the parent listed last passes it on."""
        import cloaca

        with cloaca.WorkflowBuilder("parallel_change_diamond") as builder:
            builder.description("One parent changes the key")

            @cloaca.task(id="split")
            def split(context):
                context.set("status", "new")
                return context

            @cloaca.task(id="extract", dependencies=["split"])
            def extract(context):
                context.set("status", "done")
                return context

            @cloaca.task(id="enrich", dependencies=["split"])
            def enrich(context):
                return context

            @cloaca.task(id="last", dependencies=["extract", "enrich"])
            def last(context):
                context.set("last_read", context.get("status"))
                return context

        result = shared_runner.execute("parallel_change_diamond", cloaca.Context({}))

        assert result.status == "Completed"
        assert result.final_context.get("last_read") == "done"

    def test_change_further_up_a_branch_stays(self, shared_runner):
        """The change is one task before the parent."""
        import cloaca

        with cloaca.WorkflowBuilder("parallel_change_long_branch") as builder:
            builder.description("The change is one task before the parent")

            @cloaca.task(id="split")
            def split(context):
                context.set("status", "new")
                return context

            @cloaca.task(id="b", dependencies=["split"])
            def b(context):
                context.set("status", "done")
                return context

            @cloaca.task(id="d", dependencies=["b"])
            def d(context):
                return context

            @cloaca.task(id="c", dependencies=["split"])
            def c(context):
                return context

            @cloaca.task(id="last", dependencies=["d", "c"])
            def last(context):
                context.set("last_read", context.get("status"))
                return context

        result = shared_runner.execute("parallel_change_long_branch", cloaca.Context({}))

        assert result.status == "Completed"
        assert result.final_context.get("last_read") == "done"

    def test_removal_stays_and_a_new_context_removes_nothing(self, shared_runner):
        """`del` is a removal. A key that is only missing in a new context is not."""
        import cloaca

        with cloaca.WorkflowBuilder("parallel_change_removal") as builder:
            builder.description("One branch removes a key, one returns a new context")

            @cloaca.task(id="split")
            def split(context):
                context.set("draft", True)
                context.set("notes", "x")
                context.set("other", 1)
                return context

            @cloaca.task(id="with_del", dependencies=["split"])
            def with_del(context):
                del context["draft"]
                return context

            @cloaca.task(id="with_remove", dependencies=["split"])
            def with_remove(context):
                context.remove("notes")
                return context

            @cloaca.task(id="fresh", dependencies=["split"])
            def fresh(context):
                return cloaca.Context({"fresh": 1})

            @cloaca.task(id="keep", dependencies=["split"])
            def keep(context):
                return context

            @cloaca.task(id="last", dependencies=["with_del", "with_remove", "fresh", "keep"])
            def last(context):
                context.set("last_read", sorted(context.to_dict()))
                return context

        result = shared_runner.execute("parallel_change_removal", cloaca.Context({}))

        assert result.status == "Completed"
        assert result.final_context.get("last_read") == ["fresh", "other", "task_attempt"]

    def test_removal_stays_after_a_graph_callback(self, shared_runner):
        """`post_invocation` gets a copy of the context, and the removal goes with it."""
        import cloaca

        with cloaca.WorkflowBuilder("parallel_change_callback") as builder:
            builder.description("The task that removes the key also runs a graph")
            graph = cloaca.ComputationGraphBuilder("parallel_change_graph", graph={"emit": {}})
            with graph:

                @cloaca.node
                def emit(context):
                    return {"emitted": True}

            @cloaca.task(id="split")
            def split(context):
                context.set("draft", True)
                return context

            @cloaca.task(
                id="removes", dependencies=["split"], invokes=graph, post_invocation=lambda c: c
            )
            def removes(context):
                del context["draft"]
                return context

            @cloaca.task(id="keep", dependencies=["split"])
            def keep(context):
                return context

            @cloaca.task(id="last", dependencies=["removes", "keep"])
            def last(context):
                context.set("last_read", "draft" in context)
                return context

        result = shared_runner.execute("parallel_change_callback", cloaca.Context({}))

        assert result.status == "Completed"
        assert result.final_context.get("last_read") is False
