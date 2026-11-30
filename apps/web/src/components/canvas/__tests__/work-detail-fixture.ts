/** Work detail payload shared by the two cross-surface event-binding suites. */
export function workDetail(workId: string, worldId: string | null) {
  return {
    work_id: workId,
    status: 'active',
    title: `Work ${workId}`,
    long_term_goal: '',
    initial_idea: '',
    intake_status: 'complete',
    world_id: worldId ?? undefined,
    inspiration_log: [],
    primary_preset_id: 'preset-a',
    schedule_ids: [],
    created_at: '2026-01-01T00:00:00Z',
    updated_at: '2026-01-01T00:00:00Z',
    current_stage: 'draft',
    stage_status: 'active',
    auto_chain_enabled: false,
    auto_chain_interrupted: false,
    auto_review_master_on_timeout: false,
    total_planned_chapters: 0,
    current_chapter: 0,
  };
}
