//! VideoToolbox H.264 하드웨어 디코더. Annex B 입력을 egui 이미지로 바꾼다.

use std::{ffi::c_void, ptr, ptr::NonNull};

use anyhow::{Context, Result, bail, ensure};
use eframe::egui::{Color32, ColorImage};
use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::*;
use objc2_core_video::*;
use objc2_video_toolbox::*;

use crate::protocol::nal_units;

pub struct Decoder {
    session: CFRetained<VTDecompressionSession>,
    format: CFRetained<CMFormatDescription>,
}

/// `decode_frame`을 비동기 플래그 없이 부르므로 반환 전에 같은 호출 안에서 실행된다.
unsafe extern "C-unwind" fn on_frame(
    _ref: *mut c_void,
    out: *mut c_void,
    status: i32,
    _flags: VTDecodeInfoFlags,
    image: *mut CVImageBuffer,
    _pts: CMTime,
    _dur: CMTime,
) {
    // SAFETY: `out`은 decode()의 스택에 있는 Option<ColorImage>이고 콜백은 동기 호출이다.
    unsafe {
        if status == 0
            && let Some(image) = image.as_ref()
        {
            *out.cast::<Option<ColorImage>>() = copy_bgra(image);
        }
    }
}

unsafe fn copy_bgra(buf: &CVPixelBuffer) -> Option<ColorImage> {
    unsafe {
        let lock = CVPixelBufferLockFlags::ReadOnly;
        if CVPixelBufferLockBaseAddress(buf, lock) != 0 {
            return None;
        }
        let (w, h) = (CVPixelBufferGetWidth(buf), CVPixelBufferGetHeight(buf));
        let stride = CVPixelBufferGetBytesPerRow(buf);
        let base = CVPixelBufferGetBaseAddress(buf).cast::<u8>();
        let image = (!base.is_null()).then(|| {
            let mut px = Vec::with_capacity(w * h);
            for y in 0..h {
                let row = std::slice::from_raw_parts(base.add(y * stride), w * 4);
                px.extend(row.as_chunks::<4>().0.iter().map(|p| Color32::from_rgb(p[2], p[1], p[0])));
            }
            ColorImage::new([w, h], px)
        });
        CVPixelBufferUnlockBaseAddress(buf, lock);
        image
    }
}

fn check(status: i32, what: &str) -> Result<()> {
    ensure!(status == 0, "{what} 실패 (OSStatus {status})");
    Ok(())
}

/// Create 규칙으로 받은 포인터의 소유권을 가져온다.
unsafe fn owned<T: objc2_core_foundation::Type>(p: *mut T, what: &str) -> Result<CFRetained<T>> {
    let p = NonNull::new(p).with_context(|| format!("{what}: null"))?;
    Ok(unsafe { CFRetained::from_raw(p) })
}

impl Decoder {
    /// `config`는 SPS/PPS가 담긴 설정 패킷이다.
    pub fn new(config: &[u8]) -> Result<Self> {
        let nals = nal_units(config);
        let find = |ty| nals.iter().copied().find(|n| n[0] & 0x1f == ty);
        let (Some(sps), Some(pps)) = (find(7), find(8)) else {
            bail!("영상 설정에 SPS/PPS가 없습니다");
        };
        let mut sets = [NonNull::from(&sps[0]), NonNull::from(&pps[0])];
        let mut sizes = [sps.len(), pps.len()];
        // SAFETY: 모든 포인터는 호출 동안 유효하고 결과는 Create 규칙을 따른다.
        unsafe {
            let mut format: *const CMFormatDescription = ptr::null();
            check(
                CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    None,
                    2,
                    NonNull::from(&mut sets[0]),
                    NonNull::from(&mut sizes[0]),
                    4,
                    NonNull::from(&mut format),
                ),
                "영상 형식 생성",
            )?;
            let format = owned(format.cast_mut(), "영상 형식")?;

            let bgra = CFNumber::new_i32(kCVPixelFormatType_32BGRA as i32);
            let value: &CFType = &bgra;
            let attrs = CFDictionary::<CFString, CFType>::from_slices(&[kCVPixelBufferPixelFormatTypeKey], &[value]);
            let callback = VTDecompressionOutputCallbackRecord {
                decompressionOutputCallback: Some(on_frame),
                decompressionOutputRefCon: ptr::null_mut(),
            };
            let mut session = ptr::null_mut();
            check(
                VTDecompressionSession::create(
                    None,
                    &format,
                    None,
                    Some(attrs.as_opaque()),
                    &callback,
                    NonNull::from(&mut session),
                ),
                "디코더 생성",
            )?;
            Ok(Self { session: owned(session, "디코더")?, format })
        }
    }

    pub fn decode(&mut self, annex_b: &[u8]) -> Result<Option<ColorImage>> {
        let mut data = Vec::with_capacity(annex_b.len() + 16);
        for nal in nal_units(annex_b) {
            data.extend((nal.len() as u32).to_be_bytes());
            data.extend(nal);
        }
        if data.is_empty() {
            return Ok(None);
        }
        let mut out: Option<ColorImage> = None;
        // SAFETY: 블록 버퍼는 자체 메모리를 할당해 복사하고, `out`은 동기 디코딩 동안 살아 있다.
        unsafe {
            let mut block = ptr::null_mut();
            check(
                CMBlockBuffer::create_with_memory_block(
                    None,
                    ptr::null_mut(),
                    data.len(),
                    None,
                    ptr::null(),
                    0,
                    data.len(),
                    kCMBlockBufferAssureMemoryNowFlag,
                    NonNull::from(&mut block),
                ),
                "블록 버퍼 생성",
            )?;
            let block = owned(block, "블록 버퍼")?;
            check(
                CMBlockBuffer::replace_data_bytes(NonNull::from(&data[0]).cast(), &block, 0, data.len()),
                "블록 버퍼 복사",
            )?;
            let size = data.len();
            let mut sample = ptr::null_mut();
            check(
                CMSampleBuffer::create_ready(
                    None,
                    Some(&block),
                    Some(&self.format),
                    1,
                    0,
                    ptr::null(),
                    1,
                    &size,
                    NonNull::from(&mut sample),
                ),
                "샘플 버퍼 생성",
            )?;
            let sample = owned(sample, "샘플 버퍼")?;
            check(
                self.session.decode_frame(&sample, VTDecodeFrameFlags(0), (&raw mut out).cast(), ptr::null_mut()),
                "프레임 디코딩",
            )?;
        }
        Ok(out)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: 세션은 유효하며 이후 사용되지 않는다.
        unsafe { self.session.invalidate() }
    }
}
