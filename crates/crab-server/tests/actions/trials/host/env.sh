# The folder with the VM, the keys and the media. Source this file.
export CRAB_TRIALS=${CRAB_TRIALS:-/Volumes/Workspace/CrabBuild/av}
export COLIMA_HOME=$CRAB_TRIALS DOCKER_CONFIG=$CRAB_TRIALS/docker
unset DOCKER_HOST DOCKER_CONTEXT
