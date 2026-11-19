//! bge-m3 的 ColBERT 投影层
//!
//! GGUF 里没有 `colbert_linear`，但它在 `BAAI/bge-m3` 仓库的
//! `colbert_linear.pt` 里（PyTorch zip 格式，fp16）。离线提取成两个裸 f16 文件：
//!
//! - `colbert_weight.f16`：`(dim_out, dim_in)` row-major
//! - `colbert_bias.f16`：`(dim_out,)`
//!
//! 计算：`y = W @ x + b`，再 L2 归一化，得到 ColBERT token 向量。
//!
//! # 为什么用裸 f16 而不是 safetensors
//!
//! safetensors 需要 `safetensors` crate（+ `serde_json`）解析头部。
//! 但这里只有两个定长张量、无元数据需求，裸 f16 只要「字节数能被 2 整除」
//! 就能解析——省一个依赖，且提取脚本更简单（`pt` → `numpy` → `tobytes`）。
//!
//! # 为什么不用 `ndarray`
//!
//! 只有一次矩阵乘，手写 `dot` 循环比构造 `Array2` 更快也更省内存。
//! `ndarray` 是 `onnx` feature 的依赖，`gguf` feature 不该被迫引入它。

use dayu_domain::error::EmbeddingError;
use half::f16;
use std::path::Path;

/// 线性投影层 `y = W @ x + b`
pub struct ColbertLinear {
    /// `(dim_out, dim_in)` row-major
    weight: Vec<f32>,
    bias: Vec<f32>,
    dim_out: usize,
    dim_in: usize,
}

impl ColbertLinear {
    /// 从目录加载 `colbert_weight.f16` + `colbert_bias.f16`
    pub fn load(dir: &Path) -> Result<Self, EmbeddingError> {
        let w_path = dir.join("colbert_weight.f16");
        let b_path = dir.join("colbert_bias.f16");

        let w_raw = std::fs::read(&w_path).map_err(|e| {
            EmbeddingError::InferenceFailed(format!("读取 {}：{e}", w_path.display()))
        })?;
        let b_raw = std::fs::read(&b_path).map_err(|e| {
            EmbeddingError::InferenceFailed(format!("读取 {}：{e}", b_path.display()))
        })?;

        if w_raw.len() % 2 != 0 || b_raw.len() % 2 != 0 {
            return Err(EmbeddingError::InferenceFailed(
                "f16 文件的字节数必须是偶数".into(),
            ));
        }
        if b_raw.is_empty() {
            return Err(EmbeddingError::InferenceFailed(
                "colbert_bias.f16 为空".into(),
            ));
        }

        let dim_out = b_raw.len() / 2;
        let total = w_raw.len() / 2;
        if total % dim_out != 0 {
            return Err(EmbeddingError::InferenceFailed(format!(
                "weight 元素数 {total} 不能被 dim_out {dim_out} 整除"
            )));
        }
        let dim_in = total / dim_out;

        Ok(Self {
            weight: decode_f16(&w_raw),
            bias: decode_f16(&b_raw),
            dim_out,
            dim_in,
        })
    }

    /// 输入维度
    pub fn dim_in(&self) -> usize {
        self.dim_in
    }

    /// 输出维度
    pub fn dim_out(&self) -> usize {
        self.dim_out
    }

    /// `y = W @ x + b`
    pub fn apply(&self, x: &[f32]) -> Result<Vec<f32>, EmbeddingError> {
        if x.len() != self.dim_in {
            return Err(EmbeddingError::DimensionMismatch {
                expected: self.dim_in,
                actual: x.len(),
            });
        }
        let mut out = Vec::with_capacity(self.dim_out);
        for i in 0..self.dim_out {
            let row = &self.weight[i * self.dim_in..(i + 1) * self.dim_in];
            let dot: f32 = row.iter().zip(x).map(|(a, b)| a * b).sum();
            out.push(dot + self.bias[i]);
        }
        Ok(out)
    }
}

/// 小端 f16 字节流 → `Vec<f32>`
fn decode_f16(raw: &[u8]) -> Vec<f32> {
    raw.chunks_exact(2)
        .map(|c| f16::from_bits(u16::from_le_bytes([c[0], c[1]])).to_f32())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// 写一个最小可用的权重目录
    fn write_weights(dir: &Path, dim_out: usize, dim_in: usize, w: &[f32], b: &[f32]) {
        std::fs::create_dir_all(dir).unwrap();
        let mut fw = std::fs::File::create(dir.join("colbert_weight.f16")).unwrap();
        for x in w {
            fw.write_all(&f16::from_f32(*x).to_bits().to_le_bytes()).unwrap();
        }
        let mut fb = std::fs::File::create(dir.join("colbert_bias.f16")).unwrap();
        for x in b {
            fb.write_all(&f16::from_f32(*x).to_bits().to_le_bytes()).unwrap();
        }
        assert_eq!(w.len(), dim_out * dim_in);
        assert_eq!(b.len(), dim_out);
    }

    #[test]
    fn apply_computes_identity_like_projection() {
        let dir = std::env::temp_dir().join("dayu_colbert_test_identity");
        let _ = std::fs::remove_dir_all(&dir);
        // 2×2 单位矩阵 + 零偏置
        write_weights(&dir, 2, 2, &[1.0, 0.0, 0.0, 1.0], &[0.0, 0.0]);
        let lin = ColbertLinear::load(&dir).unwrap();
        assert_eq!(lin.dim_in(), 2);
        assert_eq!(lin.dim_out(), 2);

        let y = lin.apply(&[3.0, -4.0]).unwrap();
        assert!((y[0] - 3.0).abs() < 1e-3);
        assert!((y[1] + 4.0).abs() < 1e-3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_includes_bias() {
        let dir = std::env::temp_dir().join("dayu_colbert_test_bias");
        let _ = std::fs::remove_dir_all(&dir);
        write_weights(&dir, 1, 2, &[1.0, 1.0], &[10.0]);
        let lin = ColbertLinear::load(&dir).unwrap();
        let y = lin.apply(&[1.0, 2.0]).unwrap();
        assert!((y[0] - 13.0).abs() < 1e-2, "got {}", y[0]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dimension_mismatch_is_rejected() {
        let dir = std::env::temp_dir().join("dayu_colbert_test_dimmismatch");
        let _ = std::fs::remove_dir_all(&dir);
        write_weights(&dir, 2, 3, &[0.0; 6], &[0.0; 2]);
        let lin = ColbertLinear::load(&dir).unwrap();
        match lin.apply(&[1.0, 2.0]) {
            Err(EmbeddingError::DimensionMismatch { expected, actual }) => {
                assert_eq!(expected, 3);
                assert_eq!(actual, 2);
            }
            _ => panic!("期望 DimensionMismatch"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_files_report_error() {
        let dir = std::env::temp_dir().join("dayu_colbert_test_missing");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(ColbertLinear::load(&dir).is_err());
    }

    #[test]
    fn odd_byte_length_is_rejected() {
        let dir = std::env::temp_dir().join("dayu_colbert_test_odd");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("colbert_weight.f16"), [0u8; 3]).unwrap();
        std::fs::write(dir.join("colbert_bias.f16"), [0u8; 2]).unwrap();
        assert!(ColbertLinear::load(&dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
