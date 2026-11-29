# First task timing

The First task timing workflow builds the pinned pre-P0 revision and the
selected revision on the same hosted runner. Each of the three pairs uses
fresh local state and a new browser profile. The dashboard is already running
and knows one project. The clock starts on navigation to Home, stops once
when the stand-in agent receives the prompt, and again when its result is
visible on Home. The run summary has medians. The artifact has individual
samples and the launch flow each exercised. If both sides report
`explicit-id`, the candidate still uses the baseline web launch flow. Run
the workflow again after the new web start form ships.

## Fresh-user walkthrough

Assign each participant who is new to Tend to one revision. Use the pre-P0
commit `cf546da4` and the commit containing the shipped task flow. Give both
groups the same prepared account and small Git repository. Reset Tend and
browser state between participants, and record the revision, surface, language
and provider for each session.

Start the clock when the participant opens the project README. Ask them to
use Tend to add a greeting to `greeting.txt` and find the finished result.
Record when their first prompt reaches the agent, when they first see the
result in Tend, and any help, detours or setup time. End the observation after
ten minutes and count unfinished milestones separately. Compare completion
rates, medians for completed milestones, and where participants needed help.
Keep task text and paths out of the shared results.

The CI clock starts later and the provider is deterministic. Use it to
measure the dashboard path consistently, and use fresh users to measure
installation, discovery and real provider time.
