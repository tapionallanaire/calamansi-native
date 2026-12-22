//! Where a decoded picture's planes are in the buffer MediaCodec gives it in.

use zakuro_gpu::movie::Yuv;

#[derive(Clone, Copy, Debug)]
pub struct Layout {
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    /// rows from one plane's start to the next's.
    pub slice: usize,
    /// left and top of the picture in the buffer.
    pub left: usize,
    pub top: usize,
    pub planar: bool,
}

/// a decoded picture's planes inside the buffer it came out in.
pub fn picture(data: &[u8], layout: Layout) -> Option<Yuv<'_>> {
    let Layout { width, height, stride, slice, left, top, planar } = layout;
    if width < 2 || height < 2 || stride < width {
        return None;
    }
    let luma = stride * slice;
    // what zakuro_gpu::movie::canvas reads of each plane: rows of the
    // picture, the last one only as wide as the picture
    let y = data.get(top * stride + left..)?;
    let rows = |count: usize, stride: usize, width: usize| (count - 1) * stride + width;
    if y.len() < rows(height, stride, width) {
        return None;
    }
    let (u, v, uv_stride, uv_step) = if planar {
        // I420: U then V, each a quarter of the luma at half the stride
        let half = stride / 2;
        let chroma = (top / 2) * half + left / 2;
        let u = data.get(luma + chroma..)?;
        let v = data.get(luma + half * (slice / 2) + chroma..)?;
        (u, v, half, 1)
    } else {
        // NV12: U and V interleaved at the luma's stride
        let chroma = luma + (top / 2) * stride + (left / 2) * 2;
        (data.get(chroma..)?, data.get(chroma + 1..)?, stride, 2)
    };
    let chroma_width = (width / 2 - 1) * uv_step + 1;
    if u.len() < rows(height / 2, uv_stride, chroma_width) || v.len() < rows(height / 2, uv_stride, chroma_width) {
        return None;
    }
    Some(Yuv { width, height, y, y_stride: stride, u, v, uv_stride, uv_step })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NV12: Layout = Layout { width: 4, height: 4, stride: 8, slice: 6, left: 2, top: 2, planar: false };

    #[test]
    fn planes_start_at_the_crop_in_a_padded_buffer() {
        // each byte says where it is: 6 rows of luma, then 3 of chroma
        let data: Vec<u8> = (0..72).collect();
        let yuv = picture(&data, NV12).unwrap();
        assert_eq!((yuv.width, yuv.height, yuv.y_stride, yuv.uv_stride, yuv.uv_step), (4, 4, 8, 8, 2));
        assert_eq!((yuv.y[0], yuv.u[0], yuv.v[0]), (2 * 8 + 2, 48 + 8 + 2, 48 + 8 + 3));

        let yuv = picture(&data, Layout { planar: true, ..NV12 }).unwrap();
        assert_eq!((yuv.uv_stride, yuv.uv_step), (4, 1));
        assert_eq!((yuv.u[0], yuv.v[0]), (48 + 4 + 1, 48 + 12 + 4 + 1));
    }

    #[test]
    fn a_buffer_too_short_for_its_picture_is_refused() {
        // the last chroma row need only reach the picture's right edge
        let data = vec![0u8; 72];
        assert!(picture(&data[..70], NV12).is_some());
        assert!(picture(&data[..69], NV12).is_none());
        assert!(picture(&[], NV12).is_none());
        assert!(picture(&data, Layout { width: 0, ..NV12 }).is_none());
        assert!(picture(&data, Layout { stride: 2, ..NV12 }).is_none());
    }
}
