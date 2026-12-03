The first-run dialogs real Claude Code drew on jiun-mini (C4-D, Claude Code
2.1.333), as the stand-in `claude` redraws them. `{folder}` is the task's
checkout. `worker_startup::tests::mac_first_run_stand_in_draws_the_guided_dialogs`
holds them to the exact matchers behind Your turn and the Start box's "What
you'll see next", so the stand-in cannot drift from what Tend recognizes.
