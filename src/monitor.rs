//! Фоновый сборщик системных метрик: CPU/RAM/Swap (sysinfo) и GPU (NVML).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use nvml_wrapper::enum_wrappers::device::TemperatureSensor;
use nvml_wrapper::Nvml;
use sysinfo::System;

#[derive(Clone, Debug)]
pub struct GpuMetrics {
    pub name: String,
    pub vram_used: u64,
    pub vram_total: u64,
    pub temperature_c: u32,
    pub utilization_pct: u32,
}

#[derive(Clone, Debug)]
pub struct Metrics {
    pub cpu_percent: f32,
    pub cpu_count: usize,
    pub ram_used: u64,
    pub ram_total: u64,
    pub swap_used: u64,
    pub swap_total: u64,
    pub gpu: Option<GpuMetrics>,
    pub gpu_error: Option<String>,
}

pub struct MonitorHandle {
    stop: Arc<AtomicBool>,
    receiver: Receiver<Metrics>,
    thread: Option<JoinHandle<()>>,
}

impl MonitorHandle {
    pub fn start() -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let (sender, receiver) = mpsc::channel();

        let thread = thread::Builder::new()
            .name("llama-monitor".to_owned())
            .spawn(move || monitor_loop(sender, thread_stop))?;

        Ok(Self {
            stop,
            receiver,
            thread: Some(thread),
        })
    }

    pub fn try_recv(&self) -> Option<Metrics> {
        self.receiver.try_recv().ok()
    }
}

impl Drop for MonitorHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn monitor_loop(sender: mpsc::Sender<Metrics>, stop: Arc<AtomicBool>) {
    let mut system = loop {
        match System::new() {
            Ok(system) => break system,
            Err(_) if !stop.load(Ordering::Relaxed) => {
                thread::sleep(Duration::from_secs(1));
            }
            Err(_) => return,
        }
    };
    system.refresh_memory();
    system.refresh_cpu_usage();
    let cpu_count = system.cpus().len();

    let mut nvml = Nvml::init().ok();
    let mut last_nvml_retry = Instant::now();
    let mut gpu_error = if nvml.is_none() {
        Some("NVML недоступен. Проверь драйвер NVIDIA (nvidia-smi должен работать).".to_owned())
    } else {
        None
    };

    // Первый замер CPU должен иметь интервал, иначе sysinfo вернёт 0.
    wait_second(&stop);
    if stop.load(Ordering::Relaxed) {
        return;
    }

    loop {
        system.refresh_cpu_usage();
        system.refresh_memory();

        if nvml.is_none() && last_nvml_retry.elapsed() >= Duration::from_secs(30) {
            last_nvml_retry = Instant::now();
            if let Ok(initialized) = Nvml::init() {
                nvml = Some(initialized);
                gpu_error = None;
            }
        }

        let (gpu, current_gpu_error) = match nvml.as_ref() {
            Some(nvml) => match read_gpu(nvml) {
                Ok(metrics) => (Some(metrics), None),
                Err(error) => (None, Some(error)),
            },
            None => (None, gpu_error.clone()),
        };
        gpu_error = current_gpu_error.clone();

        let metrics = Metrics {
            cpu_percent: system.global_cpu_usage().clamp(0.0, 100.0),
            cpu_count,
            ram_used: system.used_memory(),
            ram_total: system.total_memory(),
            swap_used: system.used_swap(),
            swap_total: system.total_swap(),
            gpu,
            gpu_error: current_gpu_error,
        };

        if sender.send(metrics).is_err() {
            return;
        }

        wait_second(&stop);
        if stop.load(Ordering::Relaxed) {
            return;
        }
    }
}

fn read_gpu(nvml: &Nvml) -> Result<GpuMetrics, String> {
    let device = nvml
        .device_by_index(0)
        .map_err(|error| format!("GPU NVIDIA не найдена: {error}"))?;
    let name = device.name().unwrap_or_else(|_| "NVIDIA GPU".to_owned());
    let memory = device
        .memory_info()
        .map_err(|error| format!("Не удалось прочитать VRAM: {error}"))?;
    let temperature_c = device.temperature(TemperatureSensor::Gpu).unwrap_or(0);
    let utilization_pct = device
        .utilization_rates()
        .map(|utilization| utilization.gpu)
        .unwrap_or(0);

    Ok(GpuMetrics {
        name,
        vram_used: memory.used,
        vram_total: memory.total,
        temperature_c,
        utilization_pct,
    })
}

/// Спит ровно секунду, но проверяет флаг остановки каждые 100 мс.
fn wait_second(stop: &AtomicBool) {
    for _ in 0..10 {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }
}
