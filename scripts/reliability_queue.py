"""Summarize an aging page and a backlog plan without exposing their contents.

Reviews and claims are different units. Completion is the original request's
reported status, and says nothing about acceptance of a review.
"""


def _list(value):
    if not isinstance(value, list):
        raise ValueError
    return value


def _ids(values):
    if not all(isinstance(value, str) and value for value in _list(values)):
        raise ValueError
    return set(values)


def _originals(report):
    # aging omits this section when no old result refers to a request.
    if "originals" not in report:
        return 0, 0
    section = report["originals"]
    outcomes, requests = {}, {}
    for group in _list(section["groups"]):
        status = group["status"]
        results = _list(group["results"])
        if not results or group["count"] != len(results):
            raise ValueError
        for result in results:
            review, request = result["review_id"], result["request_id"]
            _ids([review, request])
            if (requests.setdefault(request, status) != status
                    or outcomes.setdefault(review, request) != request):
                raise ValueError
    if not outcomes or len(outcomes) != section["results"] or len(requests) != section["requests"]:
        raise ValueError
    known = {"completed", "failed", "blocked", "declined", "expired", "cancelled",
             "queued", "claimed"}
    statuses = [requests[request] for request in outcomes.values()]
    return statuses.count("completed"), sum(status not in known for status in statuses)


def _lifecycle(report):
    lifecycle = report["lifecycle"]
    old = lifecycle["old_results"]
    if type(old) is not int or old < 0 or report["days"] != 7:
        raise ValueError
    # A duplicate set can also include a younger result. Count sets rather
    # than assuming all but one copy should be discarded.
    duplicates, later = set(), set()
    for finding in _list(lifecycle["findings"]):
        ids = _ids(finding["ids"])
        if finding["relation"] == "duplicate_candidate" and len(ids) >= 2:
            duplicates.add(frozenset(ids))
        elif finding["relation"] == "later_run_filed" and ids:
            later.update(ids)
        else:
            raise ValueError
    missing = _ids(lifecycle["no_evidence_ids"])
    incomplete = _ids(lifecycle["patch_incomplete_ids"])
    completed, unchecked = _originals(report)
    if max(len(missing | incomplete), len(later), completed + unchecked) > old:
        raise ValueError
    partial = (report["complete"] is not True or report["truncated"] is not False
               or bool(_list(report["unavailable"])))
    unknown = partial or missing or incomplete or unchecked
    detail = (f"{old} open reviews aged 7d+, {completed} with a completed original, "
              f"{len(duplicates)} duplicate sets to compare, {len(later)} followed by a later run")
    if unknown:
        detail += "; coverage or evidence incomplete"
    return dict(status="unknown" if unknown else "ok", detail=detail,
                old_reviews=old, duplicate_candidate_sets=len(duplicates),
                reviews_with_later_run=len(later), completed_original_pending_reviews=completed,
                unknown_original_reviews=unchecked, reviews_without_evidence=len(missing),
                incomplete_patches=len(incomplete), partial=partial)


def _recovery(report):
    claims = report["claims"]
    ids = _ids([item["id"] for item in _list(claims["items"])])
    partial = (claims["more"] is not False or "unavailable" in claims
               or claims.get("scan_incomplete", False) is not False
               or report["liveness_checked"] is not True or report.get("critical", False) is not False
               or report["older_than_secs"] != 604800)
    # Use the plan's primary category, not a sum of overlapping signals.
    seen, interrupted, recipient, uncertain = set(), set(), set(), set()
    for batch in _list(report["plan"]):
        if batch["section"] != "claims":
            continue
        rows = _ids(batch["ids"])
        category = batch["category"]
        if seen & rows or rows - ids:
            raise ValueError
        seen.update(rows)
        if category in ("binding_unavailable", "interrupted", "worker_launch_closed"):
            interrupted.update(rows)
        elif category in ("recipient_unregistered", "recipient_not_tracked"):
            recipient.update(rows)
        elif category != "waiting":
            partial = True
        if batch.get("delivery") in ("may_have_run", "uncertain"):
            uncertain.update(rows)
        else:
            partial = True
    partial = partial or seen != ids
    # A claim alone is not evidence of a failed attempt. A closed recovery
    # card, however, does not resolve its interrupted original either.
    flagged = len(interrupted | recipient)
    status = "problem" if flagged else "unknown" if partial else "ok"
    detail = (f"{len(ids)} claims aged 7d+, {len(interrupted)} interrupted, "
              f"{len(recipient)} with unregistered or untracked recipients")
    if flagged:
        detail += "; verify execution before any retry"
    if partial:
        detail += "; partial evidence"
    return dict(status=status, detail=detail, old_claims=len(ids), flagged_claims=flagged,
                interrupted_claims=len(interrupted), recipient_unverified=len(recipient),
                may_have_run=len(uncertain), partial=partial)


def queue_checks(aging: dict, backlog: dict) -> dict:
    """An unreadable source must not conceal findings from the other."""
    checks = {}
    for name, evaluate, report in (("lifecycle", _lifecycle, aging),
                                   ("recovery", _recovery, backlog)):
        try:
            checks[name] = evaluate(report)
        except (KeyError, TypeError, ValueError, AttributeError):
            checks[name] = dict(status="unknown", detail=f"Missing or invalid {name} evidence")
    return checks
