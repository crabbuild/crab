import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";

// Use only the disposable loopback registry and a fresh home for each client.
// Keep credentials out of diagnostic output, including child process errors.
export async function qualifyClient(label, origin, owner, slug, token) {
  assert(["127.0.0.1", "localhost"].includes(origin.hostname));
  const home = await mkdtemp(join(tmpdir(), "crab-packages-"));
  const base =
    origin.origin +
    "/pkg/" +
    owner +
    "/" +
    slug +
    "/" +
    label.toLowerCase() +
    "/";
  const creds = base.replace("http://", "http://crab:" + token + "@");
  const env = {
    HOME: home,
    PATH: process.env.PATH,
    TMPDIR: home,
    LANG: "C.UTF-8",
    JAVA_HOME: process.env.JAVA_HOME,
    GRADLE_USER_HOME: join(home, "gradle"),
    RUSTUP_HOME: process.env.RUSTUP_HOME ?? join(process.env.HOME, ".rustup"),
    CARGO_HOME: join(home, ".cargo"),
    DOTNET_CLI_HOME: home,
    DOTNET_NOLOGO: "1",
    DOTNET_CLI_TELEMETRY_OPTOUT: "1",
    GEM_HOME: join(home, "gems"),
    GEM_PATH: process.env.GEM_PATH,
    DOCKER_CONFIG: home,
  };
  const write = (file, contents) =>
    writeFile(join(home, file), contents, { mode: 0o600 });
  const read = (file) => readFile(join(home, file));
  const run = async (command, args, add = {}) => {
    try {
      const { stdout } = await promisify(execFile)(command, args, {
        env: { ...env, ...add },
        cwd: home,
        timeout: 120000,
      });
      return stdout;
    } catch (error) {
      const stage = args
        .slice(0, 2)
        .filter((arg) => /^[a-z-]+$/.test(arg))
        .join(" ");
      throw new Error(
        label + " " + command + " " + stage + " failed (" + error.code + ")",
      );
    }
  };
  const verify = async (file, expected) => {
    const bytes = await read(file);
    assert.deepEqual(bytes, Buffer.from(expected));
    console.log(label, file, createHash("sha256").update(bytes).digest("hex"));
  };
  try {
    if (label === "PyPI") {
      const wheel = "crab_tool-1.0.0-py3-none-any.whl";
      await run("python3", [
        "-c",
        `from zipfile import ZipFile
with ZipFile("${wheel}", "w") as z:
 d="crab_tool-1.0.0.dist-info/"
 z.writestr(d+"METADATA","Metadata-Version: 2.1\\nName: crab-tool\\nVersion: 1.0.0\\n")
 z.writestr(d+"WHEEL","Wheel-Version: 1.0\\nGenerator: crab\\nRoot-Is-Purelib: true\\nTag: py3-none-any\\n")
 z.writestr("crab_tool.py","answer = 42\\n")
 z.writestr(d+"RECORD","crab_tool.py,,\\n")`,
      ]);
      const digest = createHash("sha256")
        .update(await read(wheel))
        .digest("hex");
      await write(
        "requirements.txt",
        `crab-tool==1.0.0 --hash=sha256:${digest}\n`,
      );
      await run(
        "twine",
        ["upload", "--non-interactive", "--repository-url", base, wheel],
        { TWINE_USERNAME: "crab", TWINE_PASSWORD: token },
      );
      await run(
        "python3",
        [
          "-m",
          "pip",
          "install",
          "--no-deps",
          "--no-cache-dir",
          "--disable-pip-version-check",
          "--target",
          "output",
          "--require-hashes",
          "-r",
          "requirements.txt",
        ],
        { PIP_INDEX_URL: creds + "simple/", PIP_CONFIG_FILE: "/dev/null" },
      );
      await verify("output/crab_tool.py", "answer = 42\n");
    } else if (label === "Cargo") {
      await mkdir(env.CARGO_HOME);
      await mkdir(join(home, "src"));
      await write(
        ".cargo/config.toml",
        `[registries.crab-test]
index = "sparse+${base}index/"
credential-provider = "cargo:token"
`,
      );
      await write(
        "Cargo.toml",
        '[package]\nname="crab-tool"\nversion="1.0.0"\nedition="2024"\n',
      );
      await write("src/lib.rs", "pub const ANSWER: u32 = 42;");
      const auth = { CARGO_REGISTRIES_CRAB_TEST_TOKEN: token };
      await run(
        "cargo",
        ["publish", "--registry", "crab-test", "--no-verify", "--allow-dirty"],
        auth,
      );
      await write(
        "Cargo.toml",
        '[package]\nname="consumer"\nversion="1.0.0"\nedition="2024"\n[dependencies]\ncrab-tool={version="=1.0.0",registry="crab-test"}\n',
      );
      await run("cargo", ["fetch"], {
        ...auth,
        CARGO_HOME: join(home, "consumer"),
      });
      const lock = await read("Cargo.lock");
      assert.match(lock.toString(), /name = "crab-tool"/);
      const checksum = lock.toString().match(/checksum = "([0-9a-f]{64})"/);
      assert(checksum);
      console.log(label, "crab-tool-1.0.0.crate", checksum[1]);
      for (const extra of [[], ["--undo"]]) {
        await run(
          "cargo",
          [
            "yank",
            "--registry",
            "crab-test",
            "--version",
            "1.0.0",
            ...extra,
            "crab-tool",
          ],
          auth,
        );
      }
    } else if (label === "RubyGems") {
      await write(
        "crab_tool.gemspec",
        `Gem::Specification.new do |s|
 s.name='crab_tool'
 s.version='1.0.0'
 s.authors=['Crab']
 s.summary='Crab tool'
 s.files=['crab_tool.rb']
end`,
      );
      await write("crab_tool.rb", "ANSWER = 42\n");
      await run("gem", ["build", "crab_tool.gemspec"]);
      await mkdir(join(home, ".gem"), { recursive: true });
      const host = base.slice(0, -1);
      await write(".gem/credentials", `---\n"${host}": "${token}"\n`);
      await run("gem", ["push", "--host", host, "crab_tool-1.0.0.gem"], {
        GEM_HOST_API_KEY: token,
      });
      await rm(join(home, "crab_tool-1.0.0.gem"));
      await write(".gemrc", ":sources:\n- " + creds + "\n");
      await run("gem", [
        "install",
        "crab_tool",
        "--no-document",
        "-v",
        "1.0.0",
        "--install-dir",
        join(home, "inst"),
      ]);
      await verify("inst/gems/crab_tool-1.0.0/crab_tool.rb", "ANSWER = 42\n");
      await write("Gemfile", `source "${creds}"\ngem "crab_tool","1.0.0"\n`);
      await run("bundle", ["install"], {
        BUNDLE_PATH: join(home, "vendor"),
        BUNDLE_RETRY: "0",
      });
      assert.match(
        (await read("Gemfile.lock")).toString(),
        /crab_tool \(1\.0\.0\)/,
      );
    } else if (label === "NuGet") {
      const major = parseInt(await run("dotnet", ["--version"]), 10);
      const framework = "net" + major + ".0";
      await write(
        "NuGet.Config",
        `<configuration><packageSources><clear/><add key="crab" value="${base}v3/index.json" allowInsecureConnections="true"/></packageSources><packageSourceCredentials><crab><add key="Username" value="crab"/><add key="ClearTextPassword" value="${token}"/></crab></packageSourceCredentials></configuration>`,
      );
      const project = (body) =>
        `<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFramework>${framework}</TargetFramework><NuGetAudit>false</NuGetAudit></PropertyGroup>${body}</Project>`;
      await write("Crab.Lib.csproj", project(""));
      await write(
        "Lib.cs",
        "public class Tool { public const int Answer = 42; }",
      );
      await run("dotnet", ["pack", "Crab.Lib.csproj", "-o", "packages"]);
      const source = ["--source", "crab", "--api-key", token];
      const file = "packages/Crab.Lib.1.0.0.nupkg";
      await run("dotnet", ["nuget", "push", file, ...source]);
      await run("dotnet", [
        "nuget",
        "delete",
        "Crab.Lib",
        "1.0.0",
        "--non-interactive",
        ...source,
      ]);
      await write(
        "Consumer.csproj",
        project(
          '<ItemGroup><PackageReference Include="Crab.Lib" Version="[1.0.0]"/></ItemGroup>',
        ),
      );
      await run("dotnet", [
        "restore",
        "Consumer.csproj",
        "--packages",
        "cold",
        "--no-http-cache",
      ]);
      await verify(
        "cold/crab.lib/1.0.0/crab.lib.1.0.0.nupkg",
        await read(file),
      );
    } else if (label === "Maven") {
      await write("value.txt", "answer=42\n");
      await run("jar", ["cf", "client.jar", "value.txt"]);
      await write(
        "settings.xml",
        `<settings><servers><server><id>crab</id><username>crab</username><password>${token}</password></server></servers></settings>`,
      );
      await run("mvn", [
        "-B",
        "-s",
        "settings.xml",
        "-Dmaven.repo.local=" + join(home, "m2"),
        "org.apache.maven.plugins:maven-deploy-plugin:3.1.4:deploy-file",
        "-DrepositoryId=crab",
        "-Durl=" + base,
        "-Dfile=client.jar",
        "-DgroupId=build.crab",
        "-DartifactId=client",
        "-Dversion=1.0.0",
        "-Dpackaging=jar",
      ]);
      await write("settings.gradle", 'rootProject.name="consumer"');
      await write(
        "build.gradle",
        `repositories { maven {
 url = uri("${base}")
 allowInsecureProtocol = true
 credentials { username="crab"; password=System.getenv("PACKAGE_TOKEN") }
 authentication { basic(BasicAuthentication) }
} }
configurations { artifact }
dependencies { artifact 'build.crab:client:1.0.0' }
tasks.register("resolve",Copy) { from configurations.artifact; into "cold" }`,
      );
      await run("gradle", ["--no-daemon", "--max-workers=2", "resolve"], {
        PACKAGE_TOKEN: token,
      });
      await verify("cold/client-1.0.0.jar", await read("client.jar"));
    } else if (label === "OCI") {
      const registry = origin.host + "/" + owner + "/" + slug;
      const auth = Buffer.from("crab:" + token).toString("base64");
      await write(
        "config.json",
        JSON.stringify({ auths: { [origin.host]: { auth } } }),
      );
      const options = [
        "--plain-http",
        "--registry-config",
        join(home, "config.json"),
      ];
      await mkdir(join(home, "chart"));
      await write(
        "chart/Chart.yaml",
        "apiVersion: v2\nname: example\nversion: 1.0.0\n",
      );
      await run("helm", ["package", "chart"]);
      await run("helm", [
        "push",
        "example-1.0.0.tgz",
        "oci://" + registry,
        ...options,
      ]);
      await mkdir(join(home, "cold"));
      await run("helm", [
        "pull",
        "oci://" + registry + "/example",
        "--version",
        "1.0.0",
        "-d",
        "cold",
        ...options,
      ]);
      await verify("cold/example-1.0.0.tgz", await read("example-1.0.0.tgz"));
      const artifact = registry + "/sample:1";
      await write("sample.txt", "answer=42\n");
      await run("oras", ["push", artifact, "sample.txt", ...options]);
      await run("oras", ["pull", artifact, "-o", "cold", ...options]);
      await verify("cold/sample.txt", await read("sample.txt"));
      const summary = await run("conformance.test", ["-ginkgo.no-color"], {
        OCI_ROOT_URL: origin.origin,
        OCI_NAMESPACE: owner + "/" + slug + "/conformance",
        OCI_CROSSMOUNT_NAMESPACE: owner + "/" + slug + "/mount",
        OCI_USERNAME: "crab",
        OCI_PASSWORD: token,
        OCI_TEST_PULL: "1",
        OCI_TEST_PUSH: "1",
        OCI_TEST_CONTENT_DISCOVERY: "1",
        OCI_TEST_CONTENT_MANAGEMENT: "1",
        OCI_REPORT_DIR: "none",
      });
      const result = summary.match(
        /(\d+) Passed \| (\d+) Failed \| (\d+) Pending \| (\d+) Skipped/,
      );
      assert(result && Number(result[1]) > 0 && result[2] === "0");
      console.log("OCI distribution", result[0]);
    } else {
      throw new Error("unknown registry client");
    }
  } finally {
    await rm(home, { recursive: true, force: true });
  }
}
