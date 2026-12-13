use super::*;

#[test]
fn parse_proc_meminfo_typical() {
    let content = "\
MemTotal:       16384000 kB
MemFree:         2048000 kB
MemAvailable:    8192000 kB
Buffers:          512000 kB
Cached:          4096000 kB
SwapCached:            0 kB
SReclaimable:     256000 kB
";
    let info = parse_proc_meminfo(content).unwrap();
    assert_eq!(info.total, 16384000 * 1024);
    assert_eq!(info.free, 2048000 * 1024);
    // cached = Cached + Buffers + SReclaimable
    assert_eq!(info.cached, (4096000 + 512000 + 256000) * 1024);
    // used = total - free - cached = 16384000 - 2048000 - 4864000 = 9472000
    // percent = 9472000 * 100 / 16384000 = 57
    assert_eq!(info.used_percent, 57);
}

#[test]
fn parse_df_linux_typical() {
    let output = "\
Mounted on      Size         Avail
/               500000000000 200000000000
/boot           1073741824   536870912
/dev/shm        8589934592   8589934592
";
    let disks = parse_df_linux(output).unwrap();
    assert_eq!(disks.len(), 2); // /dev/shm filtered out
    assert_eq!(disks[0].path, "/");
    assert_eq!(disks[0].total, 500000000000);
    assert_eq!(disks[0].free, 200000000000);
    assert_eq!(disks[0].used_percent, 60);
}

#[test]
fn parse_df_bsd_typical() {
    let output = "\
Filesystem   1024-blocks      Used Available Capacity  Mounted on
/dev/disk1s1  976562500 488281250 488281250    50%    /
devfs               200       200         0   100%    /dev
";
    let disks = parse_df_bsd(output).unwrap();
    assert_eq!(disks.len(), 1); // devfs filtered out
    assert_eq!(disks[0].path, "/");
    assert_eq!(disks[0].total, 976562500 * 1024);
    assert_eq!(disks[0].free, 488281250 * 1024);
    assert_eq!(disks[0].used_percent, 50);
}

#[test]
fn extract_vm_stat_value_parses_correctly() {
    assert_eq!(extract_vm_stat_value("Pages free:    123456."), 123456);
    assert_eq!(extract_vm_stat_value("Pages inactive:  789."), 789);
    assert_eq!(extract_vm_stat_value("Pages purgeable:  0."), 0);
}

#[test]
fn parse_proc_meminfo_empty() {
    let info = parse_proc_meminfo("").unwrap();
    assert_eq!(info.total, 0);
    assert_eq!(info.free, 0);
    assert_eq!(info.cached, 0);
    assert_eq!(info.used_percent, 0);
}

#[test]
fn parse_df_linux_empty_returns_none() {
    let output = "Mounted on      Size         Avail\n";
    assert!(parse_df_linux(output).is_none());
}

#[test]
fn parse_df_bsd_no_physical_returns_none() {
    let output = "\
Filesystem   1024-blocks Used Available Capacity Mounted on
devfs              200  200       0   100%    /dev
";
    assert!(parse_df_bsd(output).is_none());
}

// ── GPU parsing tests ────────────────────────────────────────

#[test]
fn parse_gpu_csv_single_gpu() {
    let csv = "0, NVIDIA A100-SXM4-80GB, 87, 45000, 81920, 72\n";
    let gpus = parse_nvidia_smi_gpu_csv(csv);

    assert_eq!(gpus.len(), 1);
    assert_eq!(gpus[0].index, 0);
    assert_eq!(gpus[0].name, "NVIDIA A100-SXM4-80GB");
    assert_eq!(gpus[0].utilization, 87);
    assert_eq!(gpus[0].memory_used, 45000 * 1024 * 1024);
    assert_eq!(gpus[0].memory_total, 81920 * 1024 * 1024);
    assert_eq!(gpus[0].temperature, 72);
    assert!(gpus[0].processes.is_empty());
}

#[test]
fn parse_gpu_csv_multiple_gpus() {
    let csv = "\
0, NVIDIA A100-SXM4-80GB, 87, 45000, 81920, 72
1, NVIDIA A100-SXM4-80GB, 92, 60000, 81920, 75
2, NVIDIA A100-SXM4-80GB, 15, 2048, 81920, 45
3, NVIDIA A100-SXM4-80GB, 0, 512, 81920, 38
";
    let gpus = parse_nvidia_smi_gpu_csv(csv);

    assert_eq!(gpus.len(), 4);
    assert_eq!(gpus[0].index, 0);
    assert_eq!(gpus[1].index, 1);
    assert_eq!(gpus[2].index, 2);
    assert_eq!(gpus[3].index, 3);
    assert_eq!(gpus[1].utilization, 92);
    assert_eq!(gpus[1].temperature, 75);
    assert_eq!(gpus[3].utilization, 0);
}

#[test]
fn parse_gpu_csv_empty_output() {
    let gpus = parse_nvidia_smi_gpu_csv("");
    assert!(gpus.is_empty());
}

#[test]
fn parse_gpu_csv_whitespace_only() {
    let gpus = parse_nvidia_smi_gpu_csv("   \n  \n");
    assert!(gpus.is_empty());
}

#[test]
fn parse_gpu_csv_malformed_line_skipped() {
    // Line with too few fields is skipped
    let csv = "\
0, NVIDIA A100, 87, 45000, 81920, 72
bad line
1, NVIDIA V100, 50
2, NVIDIA A100, 30, 10000, 81920, 55
";
    let gpus = parse_nvidia_smi_gpu_csv(csv);
    assert_eq!(gpus.len(), 2);
    assert_eq!(gpus[0].index, 0);
    assert_eq!(gpus[1].index, 2);
}

#[test]
fn parse_gpu_csv_non_numeric_fields_default_to_zero() {
    let csv = "abc, NVIDIA RTX 4090, xyz, 12000, 24576, def\n";
    let gpus = parse_nvidia_smi_gpu_csv(csv);

    assert_eq!(gpus.len(), 1);
    assert_eq!(gpus[0].index, 0); // "abc" -> 0
    assert_eq!(gpus[0].name, "NVIDIA RTX 4090");
    assert_eq!(gpus[0].utilization, 0); // "xyz" -> 0
    assert_eq!(gpus[0].memory_used, 12000 * 1024 * 1024);
    assert_eq!(gpus[0].temperature, 0); // "def" -> 0
}

#[test]
fn parse_gpu_csv_memory_conversion_mib_to_bytes() {
    // 1 MiB = 1024 * 1024 bytes
    let csv = "0, GPU, 50, 1, 1, 60\n";
    let gpus = parse_nvidia_smi_gpu_csv(csv);

    assert_eq!(gpus[0].memory_used, 1_048_576); // 1 MiB
    assert_eq!(gpus[0].memory_total, 1_048_576); // 1 MiB
}

#[test]
fn parse_gpu_csv_mixed_gpu_types() {
    let csv = "\
0, NVIDIA GeForce RTX 4090, 45, 8192, 24576, 65
1, NVIDIA Tesla T4, 100, 15360, 15360, 82
";
    let gpus = parse_nvidia_smi_gpu_csv(csv);

    assert_eq!(gpus.len(), 2);
    assert_eq!(gpus[0].name, "NVIDIA GeForce RTX 4090");
    assert_eq!(gpus[1].name, "NVIDIA Tesla T4");
    assert_eq!(gpus[1].utilization, 100);
    assert_eq!(gpus[1].memory_used, gpus[1].memory_total);
}

#[test]
fn parse_process_csv_typical() {
    let csv = "\
1234, python3, 28000
5678, jupyter-lab, 4096
9012, tensorboard, 512
";
    let procs = parse_nvidia_smi_process_csv(csv);

    assert_eq!(procs.len(), 3);
    assert_eq!(procs[0].pid, 1234);
    assert_eq!(procs[0].name, "python3");
    assert_eq!(procs[0].mem_used, 28000 * 1024 * 1024);
    assert_eq!(procs[1].pid, 5678);
    assert_eq!(procs[1].name, "jupyter-lab");
    assert_eq!(procs[2].pid, 9012);
    assert_eq!(procs[2].name, "tensorboard");
}

#[test]
fn parse_process_csv_empty_no_processes() {
    let procs = parse_nvidia_smi_process_csv("");
    assert!(procs.is_empty());
}

#[test]
fn parse_process_csv_whitespace_only() {
    let procs = parse_nvidia_smi_process_csv("  \n  \n");
    assert!(procs.is_empty());
}

#[test]
fn parse_process_csv_malformed_lines_skipped() {
    let csv = "\
1234, python3, 28000
bad
5678
9012, tensorboard, 512
";
    let procs = parse_nvidia_smi_process_csv(csv);
    assert_eq!(procs.len(), 2);
    assert_eq!(procs[0].pid, 1234);
    assert_eq!(procs[1].pid, 9012);
}

#[test]
fn parse_process_csv_non_numeric_pid_defaults_to_zero() {
    let csv = "abc, python3, 1024\n";
    let procs = parse_nvidia_smi_process_csv(csv);

    assert_eq!(procs.len(), 1);
    assert_eq!(procs[0].pid, 0);
    assert_eq!(procs[0].name, "python3");
    assert_eq!(procs[0].mem_used, 1024 * 1024 * 1024);
}

#[test]
fn parse_process_csv_memory_conversion() {
    let csv = "100, train.py, 40960\n";
    let procs = parse_nvidia_smi_process_csv(csv);

    // 40960 MiB = 40960 * 1024 * 1024 bytes
    assert_eq!(procs[0].mem_used, 40960 * 1024 * 1024);
}
