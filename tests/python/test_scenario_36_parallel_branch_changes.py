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
