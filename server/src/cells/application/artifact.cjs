// Executed by the parent inside the existing sandbox. An inventory and
// subsequent bounded reads use the same workspace policy. No job credentials.
"use strict";
const fs = require("node:fs");
const { createHash } = require("node:crypto");
const { join } = require("node:path");
const args = JSON.parse(process.argv[1]);
valid(["temp", "home", "workspace"].includes(args.root));
const root = join(process.env.TMPDIR, args.root);
let budget = args.limit;
function valid(value) {
    if (!value) throw new Error("invalid artifact entry");
}
function file(path, size, offset, length) {
    const fd = fs.openSync(join(root, path), fs.constants.O_RDONLY | fs.constants.O_NOFOLLOW | fs.constants.O_NONBLOCK);
    try {
        const stat = fs.fstatSync(fd);
        valid(stat.isFile() && stat.nlink === 1 && stat.size === size && length <= budget);
        budget -= length;
        const data = Buffer.alloc(length);
        valid(fs.readSync(fd, data, 0, length, offset) === length);
        return data;
    } finally {
        fs.closeSync(fd);
    }
}

function inspect(path) {
    let dir = root;
    valid(fs.lstatSync(dir).isDirectory());
    const parts = path.split("/");
    for (const name of parts.slice(0, -1)) {
        dir = join(dir, name);
        const stat = fs.lstatSync(dir, { throwIfNoEntry: false });
        if (!stat) return;
        valid(stat.isDirectory());
    }
    return fs.lstatSync(join(root, path), { throwIfNoEntry: false });
}

if (args.ranges) {
    for (const [path, size, start, length] of args.ranges) {
        valid(inspect(path)?.isFile());
        process.stdout.write(file(path, size, start, length));
    }
} else if (args.selected) {
    const entries = args.selected.map(path => {
        const stat = inspect(path);
        valid(stat?.isFile());
        const data = file(path, stat.size, 0, stat.size);
        return {path, size: stat.size, mode: stat.mode & 0o777, sha256: createHash("sha256").update(data).digest("hex")};
    });
    process.stdout.write(JSON.stringify(entries));
} else {
    const entries = [];
    let visited = 0;
    function visit(path) {
        valid(++visited <= 2048 && path.split("/").length <= 16 && !path.includes("\ufffd"));
        if (path.split("/").some(s => s.toLowerCase() === ".git" ||
            (!args.hidden && s !== "." && s.startsWith(".")))) return;
        const stat = inspect(path);
        if (!stat && path === args.path) return;
        if (stat.isDirectory()) {
            const dir = fs.opendirSync(join(root, path));
            try {
                let entry;
                while ((entry = dir.readSync())) visit(join(path, entry.name));
            } finally {
                dir.closeSync();
            }
        } else {
            valid(stat.isFile());
            entries.push(path);
        }
    }
    visit(args.path);
    const inventory = JSON.stringify(entries);
    valid(Buffer.byteLength(inventory) <= args.limit);
    process.stdout.write(inventory);
}
