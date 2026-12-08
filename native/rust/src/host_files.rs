//! 鸿蒙宿主文件服务：把上游 v0.20.1 的 `craft::host::Files` 工单流路由到 ArkTS 文件选择器。
//!
//! v0.20.1 起上游把文件打开/保存从 `Services` 回调（pick_open/pick_save/download/host_save）
//! 迁到 `Host.files()`（`Files` trait，基于工单）：打开走 `pick()` + `take_answer()`，
//! 保存走 `save(request, bytes)` + `take_answer()`。本模块把工单流映射回既有 ArkTS 桥约定
//! （ArkTS 侧零改动）：
//!
//! - Open/OpenMany/Folder：`bridge::request("open", ...)` → ArkTS `pickDocument` 把授权文件
//!   落沙箱 `.inbox` 并回传真实路径 → `Picked::Paths`。
//! - Save：`bridge::request("save", ...)` → ArkTS `pickSave` 弹 `DocumentViewPicker.save()`
//!   回传所选名 → `bridge::request("hostsave", name, bytes)` → ArkTS `writeSave` 把字节写到
//!   picker 授权位置 → `Picked::Saved`。
//! - `read`/`write`/`exists`：`std::fs`（沙箱路径，与旧宿主 open 流相同口径）。
//!
//! 线程模型：`pick`/`save` 各起一个线程阻塞等 ArkTS 应答（`bridge::request` 内部阻塞收通道），
//! 结果写入共享工单表；egui 线程经 `take_answer` 轮询。工单流天然异步，UI 线程不阻塞。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use craft::host::{FileError, Files, PickId, PickKind, PickRequest, Picked, WriteIntent};

/// 共享工单表：`next` 发号，`answers` 存已到的应答（工单号 → 结果）。
#[derive(Default)]
struct TicketTable {
    next: Mutex<u64>,
    answers: Mutex<HashMap<u64, Picked>>,
}

/// 鸿蒙宿主的 `craft::host::Files` 实现。克隆廉价（Arc 共享工单表）。
#[derive(Default, Clone)]
pub struct HmosFiles {
    table: Arc<TicketTable>,
}

impl HmosFiles {
    fn allocate(&self) -> PickId {
        let mut next = self.table.next.lock().unwrap_or_else(|e| e.into_inner());
        *next += 1;
        PickId(*next)
    }

    fn store(&self, id: PickId, picked: Picked) {
        log::info!("[wc] HmosFiles ticket {} answered", id.0);
        self.table
            .answers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.0, picked);
    }
}

/// 桥应答里的「用户取消」判据：与旧 `file_picker` 同口径——用户在系统选择器点取消时
/// ArkTS 以 "cancelled"（或带 cancel 字样）回传，这是正常流程，不是错误。
fn is_cancel(reply: &Result<(String, Vec<u8>), String>) -> bool {
    match reply {
        Err(e) => {
            let lower = e.to_ascii_lowercase();
            lower == "cancelled" || lower.contains("cancel")
        }
        Ok(_) => false,
    }
}

impl Files for HmosFiles {
    fn pick(&self, request: PickRequest) -> PickId {
        let id = self.allocate();
        if request.kind == PickKind::Save {
            // 保存请求走上游 `save()`（带字节）通道；pick(Save) 不在既有 ArkTS 约定内，按取消处理。
            log::warn!("[wc] HmosFiles: unexpected pick(Save); answering Cancelled");
            self.store(id, Picked::Cancelled);
            return id;
        }
        let table = self.table.clone();
        std::thread::spawn(move || {
            let reply = crate::bridge::request("open", "", &[]);
            let picked = match &reply {
                Ok((name, _bytes)) if !name.is_empty() => Picked::Paths(vec![PathBuf::from(name)]),
                Ok(_) => {
                    log::warn!("[wc] HmosFiles open picker returned an empty name");
                    Picked::Cancelled
                }
                Err(_) if is_cancel(&reply) => Picked::Cancelled,
                Err(e) => {
                    log::warn!("[wc] HmosFiles open picker failed: {e}");
                    crate::bridge::notify(0, "error", e, &[]);
                    Picked::Unavailable(e.clone())
                }
            };
            log::info!("[wc] HmosFiles open ticket {} resolved", id.0);
            table.answers.lock().unwrap_or_else(|e| e.into_inner()).insert(id.0, picked);
        });
        id
    }

    fn save(&self, request: PickRequest, bytes: Vec<u8>) -> PickId {
        let id = self.allocate();
        let table = self.table.clone();
        // pickSave 的 suggested 名：有 title 就用（上游一般给文档名），空则 ArkTS 兜底 'document.docx'。
        let suggested = request.title.clone().unwrap_or_default();
        std::thread::spawn(move || {
            let reply = crate::bridge::request("save", &suggested, &[]);
            let picked = match &reply {
                Ok((name, _)) if !name.is_empty() => {
                    // name 即 pickSave 回传的解码名（≈URI）；hostsave 把字节写到 picker 授权位置。
                    match crate::bridge::request("hostsave", name, &bytes) {
                        Ok(_) => {
                            log::info!("[wc] HmosFiles save written via hostsave");
                            Picked::Saved { path: PathBuf::from(name), file_type: None }
                        }
                        Err(e) => {
                            log::warn!("[wc] HmosFiles hostsave failed: {e}");
                            Picked::Failed(e)
                        }
                    }
                }
                Ok(_) => Picked::Cancelled,
                Err(_) if is_cancel(&reply) => Picked::Cancelled,
                Err(e) => {
                    log::warn!("[wc] HmosFiles save picker failed: {e}");
                    crate::bridge::notify(0, "error", e, &[]);
                    Picked::Unavailable(e.clone())
                }
            };
            log::info!("[wc] HmosFiles save ticket {} resolved", id.0);
            table.answers.lock().unwrap_or_else(|e| e.into_inner()).insert(id.0, picked);
        });
        id
    }

    fn take_answer(&self, id: PickId) -> Option<Picked> {
        self.table.answers.lock().unwrap_or_else(|e| e.into_inner()).remove(&id.0)
    }

    fn forget(&self, id: PickId) {
        self.table.answers.lock().unwrap_or_else(|e| e.into_inner()).remove(&id.0);
    }

    fn pending_pick(&self) -> Option<craft::host::PendingPick> {
        // 工单应答由 ArkTS 异步送达；「在屏等待」状态宿主不维护（上游 wordcraft 未消费此查询）。
        None
    }

    fn read(&self, path: &Path) -> Result<Vec<u8>, FileError> {
        std::fs::read(path).map_err(FileError::from)
    }

    fn write(&self, path: &Path, bytes: &[u8], _intent: WriteIntent) -> Result<bool, FileError> {
        // 原子写：同目录临时文件 + rename（与桌面服务同口径）。沙箱路径 std::fs 可直写；
        // 沙箱外 URI 的保存在上游走 `save()`（HmosFiles::save → ArkTS writeSave），不经这里。
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| FileError::from(std::io::Error::new(std::io::ErrorKind::InvalidInput, "path has no parent")))?;
        let file_name = path
            .file_name()
            .ok_or_else(|| FileError::from(std::io::Error::new(std::io::ErrorKind::InvalidInput, "path has no file name")))?;
        let mut temp = parent.to_path_buf();
        temp.push(format!(".{}.hmos-tmp", file_name.to_string_lossy()));
        std::fs::write(&temp, bytes)?;
        std::fs::rename(&temp, path).map_err(|e| {
            let _ = std::fs::remove_file(&temp);
            FileError::from(e)
        })?;
        Ok(false)
    }

    fn exists(&self, path: &Path) -> bool {
        path.is_file()
    }

    fn last_folder(&self, _purpose: &str) -> Option<PathBuf> {
        None
    }

    fn can_pick(&self) -> bool {
        true
    }

    fn browser_saves(&self) -> bool {
        false
    }
}