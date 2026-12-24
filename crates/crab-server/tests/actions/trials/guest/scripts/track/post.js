const { env } = process;
console.log(`post ${env.STATE_name} on node ${process.versions.node.split(".")[0]} in ${env.COLOR} later [${env.LATER}] input ${env.INPUT_NAME}`);
