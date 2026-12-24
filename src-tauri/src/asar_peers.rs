//! Seed official shared peer packages from an instance's own `app.asar` into its private plugins.
//!
//! Official DSH bundles libraries such as `@deepseek-ai/schemastery` and `@deepseek-ai/cosmokit`
//! inside `resources/app.asar`. Community plugins import them as optional peer dependencies, and
//! DSH's `pnpm-workspace.yaml` uses `autoInstallPeers: false`, so a clean profile does not install
//! them. Seeding these small, runtime-matched packages lets plugins enable without
//! `ERR_MODULE_NOT_FOUND`, fully offline and without sharing files between instances.

use serde_json::Value;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

fn copy_asar_tree(
    node: &Value,
    file: &mut File,
    base: u64,
    dest: &Path,
) -> Result<usize, String> {
    let Some(children) = node.get("files").and_then(Value::as_object) else {
        return Ok(0);
    };
    let mut count = 0usize;
    for (name, child) in children {
        if name == "." || name == ".." || name.contains(['\\', '/']) {
            continue;
        }
        let target = dest.join(name);
        if let Some(sub) = child.get("files") {
            fs::create_dir_all(&target).map_err(|e| format!("创建共享依赖目录失败：{e}"))?;
            count += copy_asar_tree(child, file, base, &target)?;
            continue;
        }
        let (Some(size), Some(offset)) = (
            child.get("size").and_then(Value::as_u64),
            child.get("offset").and_then(|v| {
                v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
            }),
        ) else {
            continue;
        };
        if child.get("unpacked").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        if target.exists() {
            continue;
        }
        let start = base
            .checked_add(offset)
            .ok_or_else(|| "内置共享依赖偏移量无效。".to_string())?;
        file.seek(SeekFrom::Start(start))
            .map_err(|e| format!("定位内置共享依赖失败：{e}"))?;
        let mut remaining = size;
        let mut out = File::create(&target).map_err(|e| format!("写入共享依赖失败：{e}"))?;
        let mut buf = [0u8; 64 * 1024];
        while remaining > 0 {
            let want = remaining.min(buf.len() as u64) as usize;
            file.read_exact(&mut buf[..want])
                .map_err(|e| format!("读取内置共享依赖失败：{e}"))?;
            out.write_all(&buf[..want])
                .map_err(|e| format!("写入共享依赖失败：{e}"))?;
            remaining -= want as u64;
        }
        count += 1;
    }
    Ok(count)
}

/// Extract the bundled `@deepseek-ai/*` shared libraries into `plugins/node_modules/@deepseek-ai`.
/// Existing packages are kept so a pnpm-installed version is never overwritten. Returns file count.
pub(crate) fn seed_shared_peers(store: &Path) -> Result<usize, String> {
    let asar = store.join("resources").join("app.asar");
    if !asar.is_file() {
        return Ok(0);
    }
    let mut file = File::open(&asar).map_err(|e| format!("读取内置共享依赖失败：{e}"))?;
    let mut head = [0u8; 16];
    if file.read_exact(&mut head).is_err() || u32::from_le_bytes(head[0..4].try_into().unwrap()) != 4 {
        return Ok(0);
    }
    let header_size = u32::from_le_bytes(head[4..8].try_into().unwrap()) as u64;
    if !(8..=128 * 1024 * 1024).contains(&header_size) {
        return Ok(0);
    }
    let mut header = vec![0u8; (header_size - 4) as usize];
    file.read_exact(&mut header)
        .map_err(|e| format!("读取内置共享依赖索引失败：{e}"))?;
    let end = header.iter().position(|&b| b == 0).unwrap_or(header.len());
    let tree: Value = serde_json::from_slice(&header[..end])
        .map_err(|e| format!("解析内置共享依赖索引失败：{e}"))?;
    let Some(peers) = tree
        .pointer("/files/node_modules/files/@deepseek-ai/files")
        .and_then(Value::as_object)
    else {
        return Ok(0);
    };
    let target = store.join("plugins").join("node_modules").join("@deepseek-ai");
    fs::create_dir_all(&target).map_err(|e| format!("创建内置共享依赖目录失败：{e}"))?;
    let base = 8 + header_size;
    let mut count = 0usize;
    for (name, node) in peers {
        if name == "." || name == ".." || name.contains(['\\', '/']) {
            continue;
        }
        let pkg_dir = target.join(name);
        fs::create_dir_all(&pkg_dir).map_err(|e| format!("创建共享依赖包目录失败：{e}"))?;
        count += copy_asar_tree(node, &mut file, base, &pkg_dir)?;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asar_record(data: &[u8], offset: u64) -> Value {
        serde_json::json!({ "size": data.len(), "offset": offset.to_string() })
    }

    #[test]
    fn seed_reads_asar_header_and_skips_existing_files() {
        let root = std::env::temp_dir().join(format!("qm-asar-peers-{}", crate::util::new_id()));
        let res = root.join("resources");
        fs::create_dir_all(&res).unwrap();
        let payload = b"module.exports = 1;\n";
        let file_data = b"{\"name\":\"@deepseek-ai/schemastery\"}";
        let mut data = Vec::new();
        data.extend_from_slice(payload);
        data.extend_from_slice(file_data);
        let tree = serde_json::json!({
            "files": {
                "node_modules": { "files": {
                    "@deepseek-ai": { "files": {
                        "schemastery": { "files": {
                            "package.json": asar_record(file_data, payload.len() as u64),
                            "lib": { "files": {
                                "index.js": asar_record(payload, 0)
                            }}
                        }}
                    }}
                }}
            }
        });
        let json = serde_json::to_vec(&tree).unwrap();
        let header_size = (8 + json.len() + 4) as u32;
        let mut asar = Vec::new();
        asar.extend_from_slice(&4u32.to_le_bytes());
        asar.extend_from_slice(&header_size.to_le_bytes());
        asar.extend_from_slice(&(header_size - 4).to_le_bytes());
        asar.extend_from_slice(&(header_size - 3).to_le_bytes());
        asar.extend_from_slice(&json);
        asar.resize(8 + header_size as usize, 0);
        asar.extend_from_slice(&data);
        fs::write(res.join("app.asar"), &asar).unwrap();

        assert_eq!(seed_shared_peers(&root).unwrap(), 2);
        let dest = root.join("plugins/node_modules/@deepseek-ai/schemastery");
        assert_eq!(fs::read(dest.join("lib/index.js")).unwrap(), payload);
        assert_eq!(seed_shared_peers(&root).unwrap(), 0);
        fs::remove_dir_all(&root).unwrap();
    }
}
