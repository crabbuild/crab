//! Release operations share the repository registration namespace. The
//! repository applies admission and projection policy before entering here.
use super::*;

crate::cells::operation::dispatch! {
    Mutation release_mutation, "unknown repository operation";
    protection::Abort => "repository.releases.protection.abort",
    protection::SetPolicy => "repository.releases.protection.set_policy",
    CreateRelease => "repository.create_release",
    UpdateRelease => "repository.update_release",
    CompleteReleasePublication => "repository.complete_release_publication",
    DeleteRelease => "repository.delete_release",
    #[cfg(test)]
    asset_state::Historical => "repository.releases.asset_state.historical",
    asset_state::Prepare => "repository.releases.asset_state.prepare",
    ReserveReleaseAsset => "repository.reserve_release_asset",
    AttachReleaseAsset => "repository.attach_release_asset",
    DeleteReleaseAsset => "repository.delete_release_asset",
}

crate::cells::operation::dispatch! {
    Read release_read, "unknown repository operation";
    asset_state::GetState => "repository.releases.asset_state.get_state",
    asset_state::GetWorkspace => "repository.releases.asset_state.get_workspace",
    protection::GetPolicy => "repository.releases.protection.get_policy",
    protection::CheckTags => "repository.releases.protection.check_tags",
    GetRelease => "repository.get_release",
    GetReleaseByTag => "repository.get_release_by_tag",
    GetReleaseSubmission => "repository.get_release_submission",
    ListReleases => "repository.list_releases",
}
