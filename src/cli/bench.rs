//! `bench`：只输出四项数字，不判定通过与否（REQ-045 / REQ-090）。
//!
//! 口径：
//! - 首屏可交互耗时 = `Doc::open` + `wait_ready()` + 首页 `page(0, 50)`；
//! - 全量索引耗时 = `Doc::open` + `wait_ready()`。CSV 的索引在 open 内同步建完，
//!   `wait_ready()` 立即返回；xlsx/xls/ods 的整表解析在后台线程，`wait_ready()`
//!   阻塞到就绪，这段才是真实的全量索引耗时。
//! - 峰值内存 = 进程峰值工作集（Linux 读 `/proc/self/status` 的 `VmHWM`，
//!   Windows 调 `K32GetProcessMemoryInfo`），包含索引。
//! - 随机跳转 P95 = 200 个确定性随机行的 `page(row, 1)` 延迟的 95 分位。

use std::path::Path;
use std::time::Instant;

use super::{usage_error, CliError};
use crate::core::Doc;

const BENCH_USAGE: &str = "csv-reader bench <文件>";

pub fn bench(args: &[String]) -> Result<(), CliError> {
    let mut file: Option<String> = None;
    for a in args {
        if a.starts_with("--") {
            return Err(usage_error(format!("未知参数：{a}\n用法：{BENCH_USAGE}")));
        }
        if file.is_some() {
            return Err(usage_error(format!("多余参数：{a}\n用法：{BENCH_USAGE}")));
        }
        file = Some(a.clone());
    }
    let file = file.ok_or_else(|| usage_error(format!("缺少文件路径。用法：{BENCH_USAGE}")))?;

    let t = Instant::now();
    let d = Doc::open(Path::new(&file)).map_err(CliError::Open)?;
    let open_ms = t.elapsed().as_secs_f64() * 1000.0;

    // xlsx 必须等后台解析完成，否则 row_count() 是 0、后续四项数字全无意义。
    let t = Instant::now();
    d.wait_ready()?;
    let ready_ms = t.elapsed().as_secs_f64() * 1000.0;
    let total = d.row_count();

    let t = Instant::now();
    let _ = d.page(0, total.min(50));
    let first_ms = open_ms + ready_ms + t.elapsed().as_secs_f64() * 1000.0;
    let index_ms = open_ms + ready_ms;

    // 确定性 LCG，保证每次跑的随机样本一致，方便对比。
    let samples = total.min(200);
    let mut durations = Vec::with_capacity(samples);
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    for _ in 0..samples {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let row = ((state >> 33) as usize) % total.max(1);
        let t = Instant::now();
        let _ = d.page(row, 1);
        durations.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    durations.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let p95 = if durations.is_empty() {
        0.0
    } else {
        let idx = ((durations.len() as f64 * 0.95).ceil() as usize)
            .saturating_sub(1)
            .min(durations.len() - 1);
        durations[idx]
    };

    let peak_mb = peak_rss_bytes()
        .map(|b| b as f64 / (1024.0 * 1024.0))
        .unwrap_or(0.0);

    println!("首屏可交互耗时(ms): {first_ms:.3}");
    println!("全量索引耗时(ms): {index_ms:.3}");
    println!("峰值内存(MB): {peak_mb:.1}");
    println!("随机跳转P95(ms): {p95:.3}");
    Ok(())
}

#[cfg(target_os = "linux")]
fn peak_rss_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb * 1024);
        }
    }
    None
}

#[cfg(windows)]
#[repr(C)]
#[allow(dead_code)]
struct ProcessMemoryCounters {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcess() -> *mut core::ffi::c_void;
    fn K32GetProcessMemoryInfo(
        process: *mut core::ffi::c_void,
        counters: *mut ProcessMemoryCounters,
        cb: u32,
    ) -> i32;
}

#[cfg(windows)]
fn peak_rss_bytes() -> Option<u64> {
    let mut pmc: ProcessMemoryCounters = unsafe { core::mem::zeroed() };
    pmc.cb = core::mem::size_of::<ProcessMemoryCounters>() as u32;
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb) };
    if ok == 0 {
        None
    } else {
        Some(pmc.peak_working_set_size as u64)
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
fn peak_rss_bytes() -> Option<u64> {
    None
}
