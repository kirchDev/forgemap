"""Write the two JSON inputs for kirchDev/workflows' plan-shards action."""

import json
import os

from windows_inventory import inventory

# Median Windows suite seconds from PRs 317–320, 322 and 323. Relative weights
# approximate the expensive cases from local fixture runs. They never select tests.
SECONDS = {"collection": 935.78, "deletion": 298.12}
DEFAULT = {"agents": 1, "collection": 2, "mcp": 1, "t3": 4, "deletion": 2}
WEIGHTS = {
    "collection.Collection.test_deletion_needs_an_origin_that_the_forge_announces": 55,
    "collection.Collection.test_gitea_ssh_clones_stay_on_hosts_of_the_forge": 45,
    "collection.Collection.test_an_unusable_project_does_not_hide_its_worktrees": 40,
    "collection.Collection.test_gitlab_deletion_needs_an_announced_origin": 25,
    "collection.Collection.test_commands_need_a_home_only_where_they_use_it": 21,
    "collection.Collection.test_gitea_deletes_only_after_a_clear_answer": 20,
    "collection.Collection.test_deletion_finds_unpushed_work_in_shallow_and_partial_clones": 18,
    "collection.Collection.test_clone_fetches_recorded_submodules_recursively_on_every_forge": 15,
    "collection.Collection.test_clone_size_flags_apply_to_every_new_clone": 14,
    "collection.Collection.test_azure_addresses_reject_hidden_paths": 14,
    "collection.Collection.test_alias_clone_keeps_the_origin_of_another_repository": 14,
    "collection.Collection.test_status_never_guesses_ahead_and_behind_counts": 10,
    "collection.Collection.test_hidden_links_in_the_home_directory_count_as_hidden_folders": 10,
    "collection.Collection.test_batch_clone_limits_parallel_workers": 10,
    "mcp.Mcp.test_parallel_reads_share_the_scan_cache": 12,
    "mcp.Mcp.test_a_search_with_too_many_matches_stops_early": 10,
    "t3.T3.test_refused_or_unclear_removal_never_retries_or_forgets": 18,
    "t3.T3.test_post_delete_changes_and_failed_probes_keep_projects": 25,
    "t3.T3.test_ambiguous_coverage_identity_and_environment_retain_projects": 12,
    "t3.T3.test_uncertain_results_never_confer_ownership": 12,
    "deletion::changes_while_the_forge_answers_keep_the_repository": 70,
    "deletion::changes_while_the_forge_answers_keep_the_worktree": 34,
    "deletion::only_the_worktrees_of_the_report_are_removed": 32,
    "deletion::a_removal_that_stops_names_the_worktrees_that_are_gone": 27,
    "deletion::bare_repositories_block_deletion_and_cleanup": 24,
    "deletion::files_in_the_folder_of_an_unused_submodule_count_as_changes": 18,
    "deletion::late_changes_around_external_worktrees_keep_the_repository": 13,
    "deletion::submodule_data_blocks_deletion_and_cleanup_until_it_is_gone": 12,
    "deletion::nested_checkouts_block_deletion_but_registered_worktrees_do_not": 12,
    "deletion::a_worktree_in_another_one_is_removed_first": 9,
    "deletion::committed_links_do_not_cover_the_data_of_a_bare_repository": 7,
    "deletion::a_bare_repository_in_the_root_of_a_checkout_blocks_deletion": 7,
}


def timings(tests):
    weights = {}
    totals = dict.fromkeys(SECONDS, 0)
    for case, (target, _) in tests.items():
        suite = "deletion" if target == "deletion" else case.partition(".")[0]
        weights[case] = WEIGHTS.get(case, DEFAULT.get(suite, 2))
        totals[target] += weights[case]
    return {
        case: round(SECONDS[target] * weights[case] / totals[target], 4)
        for case, (target, _) in tests.items()
    }


if __name__ == "__main__":
    tests = inventory()
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
        for key, value in (("tests", sorted(tests)), ("timings", timings(tests))):
            print(key + "=" + json.dumps(value, separators=(",", ":"), sort_keys=True), file=output)
