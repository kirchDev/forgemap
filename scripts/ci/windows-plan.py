"""Write the two JSON inputs for kirchDev/workflows' plan-shards action."""

import json
import os

from windows_inventory import inventory

# Rounded Windows seconds from PRs #326, #329 and #332. Keep only slow cases.
# Split loops share the original estimate until we have separate runs.
# The inventory alone decides which tests exist, even if a timing goes stale.
DEFAULT = {"agents": 1.3, "collection": 1.2, "mcp": 1.5, "t3": 6.6, "deletion": 2, "windows": 2}
SECONDS = {
    "collection.Collection.test_a_cleanup_that_stops_reports_what_it_deleted": 13,
    "collection.Collection.test_alias_clone_keeps_the_origin_of_another_repository": 16,
    "collection.Collection.test_an_unusable_project_does_not_hide_its_worktrees": 29,
    "collection.Collection.test_azure_addresses_reject_hidden_paths": 5,
    "collection.Collection.test_batch_clone_limits_parallel_workers": 9,
    "collection.Collection.test_bitbucket_checkouts_match_with_both_hosts": 9,
    "collection.Collection.test_bitbucket_clones_from_the_ssh_host": 15,
    "collection.Collection.test_cleanup_deletes_only_tagged_repositories": 5,
    "collection.Collection.test_cleanup_keeps_frozen_repositories_and_delete_does_not": 5,
    "collection.Collection.test_cleanup_rechecks_remote_and_removes_only_eligible_checkouts": 9,
    "collection.Collection.test_clone_fetches_recorded_submodules_recursively_on_every_forge": 15,
    "collection.Collection.test_clone_size_flags_apply_to_every_new_clone": 17,
    "collection.Collection.test_color_can_stand_before_the_command_or_the_name": 10,
    "collection.Collection.test_color_only_styles_text_for_people": 7,
    "collection.Collection.test_commands_need_a_home_only_where_they_use_it": 17,
    "collection.Collection.test_deletion_finds_unpushed_work_in_shallow_and_partial_clones": 15,
    "collection.Collection.test_failed_submodule_keeps_the_checkout_and_names_the_git_command": 6,
    "collection.Collection.test_gitea_deletes_only_after_a_clear_answer": 25,
    "collection.Collection.test_gitea_deletion_checks_rewrites_and_renames": 14,
    "collection.Collection.test_gitea_deletion_checks_the_announced_ssh_host": 9,
    "collection.Collection.test_gitea_deletion_checks_the_http_address": 13,
    "collection.Collection.test_gitea_deletion_checks_the_ssh_address": 14,
    "collection.Collection.test_gitea_worktree_removal_checks_the_port": 5,
    "collection.Collection.test_gitea_forks_into_the_account_and_checks_the_answer": 6,
    "collection.Collection.test_gitea_https_and_batch_clones_check_the_origin": 20,
    "collection.Collection.test_gitea_ssh_clones_stay_on_hosts_of_the_forge": 20,
    "collection.Collection.test_gitea_ssh_override_stays_on_hosts_of_the_forge": 20,
    "collection.Collection.test_gitlab_deletion_needs_an_announced_origin": 22,
    "collection.Collection.test_hidden_links_in_the_home_directory_count_as_hidden_folders": 18,
    "collection.Collection.test_hooks_match_the_real_host_and_whole_namespace_parts": 6,
    "collection.Collection.test_hooks_run_for_create_fork_and_restore": 7,
    "collection.Collection.test_layout_repairs_leave_frozen_repositories_in_place": 9,
    "collection.Collection.test_output_for_programs_is_never_colored": 6,
    "collection.Collection.test_short_forms_act_like_the_wrapper": 6,
    "collection.Collection.test_short_forms_complete_in_fish_and_powershell": 7,
    "collection.Collection.test_short_forms_replace_what_has_their_name": 6,
    "collection.Collection.test_status_never_guesses_ahead_and_behind_counts": 14,
    "collection.Collection.test_sync_serializes_linked_ref_stores_within_the_worker_limit": 7,
    "deletion::a_bare_repository_in_the_root_of_a_checkout_blocks_deletion": 12,
    "deletion::a_worktree_in_another_one_is_removed_first": 14,
    "deletion::bare_repositories_block_deletion_and_cleanup": 17,
    "deletion::bare_repositories_in_linked_worktrees_are_kept": 17,
    "deletion::bare_repositories_with_linked_objects_are_kept": 12,
    "deletion::cleanup_rechecks_external_worktrees": 23,
    "deletion::cleanup_only_removes_the_reported_worktrees": 30,
    "deletion::cleanup_rechecks_local_work": 25,
    "deletion::cleanup_rechecks_nested_repositories": 25,
    "deletion::cleanup_rechecks_the_layout": 25,
    "deletion::cleanup_reports_removed_worktrees_after_a_freeze": 33,
    "deletion::cleanup_reports_removed_worktrees_after_a_late_edit": 33,
    "deletion::committed_bare_repositories_block_only_with_local_changes": 10,
    "deletion::committed_links_do_not_cover_the_data_of_a_bare_repository": 10,
    "deletion::delete_only_removes_the_reported_worktrees": 30,
    "deletion::delete_rechecks_external_worktrees": 23,
    "deletion::delete_rechecks_local_work": 25,
    "deletion::delete_rechecks_nested_repositories": 25,
    "deletion::delete_rechecks_the_layout": 25,
    "deletion::delete_reports_removed_worktrees_after_a_late_edit": 33,
    "deletion::delete_reports_removed_worktrees_after_git_fails": 33,
    "deletion::files_in_the_folder_of_an_unused_submodule_count_as_changes": 45,
    "deletion::repositories_in_git_backups_are_kept": 17,
    "deletion::nested_checkouts_block_deletion_but_registered_worktrees_do_not": 18,
    "deletion::submodule_data_blocks_deletion_and_cleanup_until_it_is_gone": 17,
    "deletion::worktree_removal_rechecks_local_work": 18,
    "deletion::worktree_removal_rechecks_nested_repositories": 18,
    "deletion::worktree_removal_rechecks_the_layout": 18,
    "mcp.Mcp.test_parallel_reads_share_the_scan_cache": 11,
    "mcp.Mcp.test_values_stay_data": 8,
    "mcp.Mcp.test_worktrees_tags_and_fetch": 5,
    "t3.T3.test_ambiguous_coverage_identity_and_environment_retain_projects": 23,
    "t3.T3.test_ambiguous_receipts_report_each_project": 6,
    "t3.T3.test_cancel_dry_run_and_disabled_removal_leave_no_t3_calls": 13,
    "t3.T3.test_checkout_commands_register_after_successful_hooks": 7,
    "t3.T3.test_concurrent_registration_in_another_environment_keeps_both_projects": 18,
    "t3.T3.test_different_checkout_root_keeps_project": 14,
    "t3.T3.test_disabled_integration_reports_each_project": 6,
    "t3.T3.test_disabled_registration_still_reports_retained_projects": 6,
    "t3.T3.test_distinct_worktree_directories_keep_project": 16,
    "t3.T3.test_duplicate_clone_skips_registration_after_hook_failure": 10,
    "t3.T3.test_empty_git_directories_keep_project": 14,
    "t3.T3.test_failed_checkout_root_keeps_project": 15,
    "t3.T3.test_incomplete_git_directories_keep_project": 11,
    "t3.T3.test_partial_cleanup_reports_only_the_removed_main_checkout": 19,
    "t3.T3.test_post_delete_changes_and_failed_probes_keep_projects": 34,
    "t3.T3.test_receipt_conflict_during_final_checks_reports_only_actual_removals": 6,
    "t3.T3.test_receipts_follow_moves_and_protect_replacements": 7,
    "t3.T3.test_redirected_git_directories_keep_project": 12,
    "t3.T3.test_refused_or_unclear_removal_never_retries_or_forgets": 26,
    "t3.T3.test_removal_only_reports_receipts_for_deleted_checkouts": 7,
    "t3.T3.test_separate_git_directory_allows_removal": 15,
    "t3.T3.test_sync_once_per_path_across_processes": 17,
    "t3.T3.test_unavailable_or_nonempty_before_deletion_prevents_removal": 8,
    "t3.T3.test_uncertain_results_never_confer_ownership": 16,
    "windows::powershell_enters_a_checkout_with_any_name": 31,
    "windows::pwsh_enters_a_checkout_with_any_name": 31,
    "windows::removing_a_worktree_deletes_junctions_and_not_their_targets": 25,
    "windows::verbatim_paths_reach_neither_git_nor_the_output": 11
}


def timings(tests):
    result = {}
    for case, (target, _) in tests.items():
        suite = case.partition(".")[0] if target == "collection" else target
        result[case] = SECONDS.get(case, DEFAULT.get(suite, 2))
    return result


if __name__ == "__main__":
    tests = inventory()
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
        for key, value in (("tests", sorted(tests)), ("timings", timings(tests))):
            print(key + "=" + json.dumps(value, separators=(",", ":"), sort_keys=True), file=output)
