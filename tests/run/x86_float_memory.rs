#[cfg(target_arch = "x86_64")]
fn main() {
    use core::arch::x86_64::*;
    #[repr(align(16))]
    struct Aligned([f32; 4]);

    let mut stored = Aligned([0.0; 4]);
    // SAFETY: x86-64 guarantees SSE.
    let reordered = unsafe { _mm_set_ps(4.0, 3.0, 2.0, 1.0) };
    // SAFETY: SSE is available and stored is aligned for a whole vector.
    unsafe { _mm_store_ps(stored.0.as_mut_ptr(), reordered) };
    assert_eq!(stored.0, [1.0, 2.0, 3.0, 4.0]);
    // SAFETY: the array remains live and aligned for all four lanes.
    let reversed = unsafe { _mm_loadr_ps(stored.0.as_ptr()) };
    // SAFETY: the destination contains four writable floats.
    unsafe { _mm_storeu_ps(stored.0.as_mut_ptr(), reversed) };
    assert_eq!(stored.0, [4.0, 3.0, 2.0, 1.0]);

    let inputs = [1.0, 2.0, 3.0];
    let mut last = 0.0;
    // SAFETY: x86-64 guarantees SSE2, the address supplies one low lane,
    // and last is a writable scalar.
    unsafe {
        let result = _mm_loadl_pd(_mm_setr_pd(0.0, 6.0), inputs.as_ptr());
        _mm_storeh_pd(&raw mut last, result);
    }
    assert_eq!(last, 6.0);

    // SAFETY: SSE and SSE2 are available and the scalar addresses are valid.
    unsafe {
        let minus_zero = -0.0f32;
        let moved = _mm_move_ss(reordered, _mm_load_ss(&minus_zero));
        _mm_storeu_ps(stored.0.as_mut_ptr(), moved);
        assert_eq!(stored.0[0].to_bits(), minus_zero.to_bits());
        assert_eq!(&stored.0[1..], &[2.0, 3.0, 4.0]);
        let mut destination = [0.0, 9.0];
        let pair = _mm_move_sd(_mm_load_sd(&6.0), _mm_set_sd(-2.0));
        _mm_store_sd(destination.as_mut_ptr(), pair);
        assert_eq!(destination, [-2.0, 9.0]);
        assert_eq!(_mm_cvtsd_f64(pair), -2.0);
        assert_eq!(_mm_cvtss_f32(_mm_set_ss(5.5)), 5.5);
    }

    // SAFETY: all source and destination slices cover the exact bytes transferred.
    unsafe {
        let source = [0xaau8, 1, 2, 3, 4, 5, 0xbb];
        let partial = _mm_loadu_si32(source.as_ptr().add(1));
        let bytes: [u8; 16] = core::mem::transmute(partial);
        assert_eq!(&bytes[..4], &[1, 2, 3, 4]);
        assert_eq!(&bytes[4..], &[0; 12]);
        let mut destination = [0x99u8; 6];
        _mm_storeu_si32(destination.as_mut_ptr().add(1), partial);
        assert_eq!(destination, [0x99, 1, 2, 3, 4, 0x99]);
    }

    let mut streamed = Aligned([0.0; 4]);
    let mut number = 0i32;
    let mut bytes = [13i8; 16];
    // SAFETY: the stream destination is 16-byte aligned and all destinations stay live.
    unsafe {
        _mm_stream_ps(streamed.0.as_mut_ptr(), reordered);
        _mm_stream_si32(&raw mut number, 271);
        let mut mask = [0i8; 16];
        mask[0] = -128;
        mask[15] = -1;
        _mm_maskmoveu_si128(_mm_set1_epi8(99), core::mem::transmute(mask), bytes.as_mut_ptr());
        _mm_sfence();
    }
    assert_eq!(streamed.0, [1.0, 2.0, 3.0, 4.0]);
    assert_eq!(number, 271);
    assert_eq!(bytes[0], 99);
    assert_eq!(bytes[15], 99);
    assert_eq!(&bytes[1..15], &[13; 14]);
    if std::is_x86_feature_detected!("sse4.1") {
        // SAFETY: the load has all sixteen readable bytes at a 16-byte aligned address.
        let loaded: [f32; 4] = unsafe { core::mem::transmute(_mm_stream_load_si128(streamed.0.as_ptr().cast())) };
        assert_eq!(loaded, streamed.0);
    }

    if std::is_x86_feature_detected!("avx") {
        let outputs = &mut [0.0; 8];
        // SAFETY: AVX was detected and outputs has eight writable lanes.
        unsafe { _mm256_storeu_ps(outputs.as_mut_ptr(), _mm256_set1_ps(2.5)) };
        assert_eq!(*outputs, [2.5; 8]);
        // SAFETY: both halves refer to live four-element arrays, including when stores overlap.
        unsafe {
            let high = [1.0f32, 2.0, 3.0, 4.0];
            let low = [11.0f32, 12.0, 13.0, 14.0];
            let value = _mm256_loadu2_m128(high.as_ptr(), low.as_ptr());
            let lanes: [f32; 8] = core::mem::transmute(value);
            assert_eq!(lanes, [11.0, 12.0, 13.0, 14.0, 1.0, 2.0, 3.0, 4.0]);
            let mut shared = [0.0f32; 4];
            let address = shared.as_mut_ptr();
            _mm256_storeu2_m128(address, address, value);
            assert_eq!(shared, high);
            let cleared: [f32; 4] = core::mem::transmute(_mm_maskload_ps(core::ptr::null(), _mm_setzero_si128()));
            assert_eq!(cleared, [0.0; 4]);
        }
    }
    if std::is_x86_feature_detected!("avx512f") && std::is_x86_feature_detected!("avx512vl") {
        // SAFETY: both AVX-512 features were detected.
        unsafe { masked_memory() };
    }
    if std::is_x86_feature_detected!("avx512fp16") {
        // SAFETY: the feature is available and both representations have 64 bytes.
        let halves: [u16; 32] = unsafe { core::mem::transmute(_mm512_setzero_ph()) };
        assert_eq!(halves, [0; 32]);
    }
    println!("{:?} {last} {:?} {number} {bytes:?}", stored.0, streamed.0);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f,avx512vl")]
fn masked_memory() {
    use core::arch::x86_64::*;

    #[repr(align(16))]
    struct Aligned(f32);
    let mut single = Aligned(2.0);
    // SAFETY: bit zero selects a single live aligned lane, while bit seven
    // has no corresponding lane in a 128-bit packed single vector.
    let merged = unsafe { _mm_mask_load_ps(_mm_set1_ps(-3.0), 0x81, &single.0) };
    let mut output = [10.0; 4];
    // SAFETY: all destination lanes are writable.
    unsafe { _mm_mask_storeu_ps(output.as_mut_ptr(), 0b0101, merged) };
    assert_eq!(output, [2.0, 10.0, -3.0, 10.0]);

    let moved = _mm_maskz_mov_ps(0b1001, merged);
    // SAFETY: only the first lane of single is written.
    unsafe { _mm_mask_store_ps(&raw mut single.0, 1, moved) };
    assert_eq!(single.0, 2.0);
    // SAFETY: the mask has no selected lanes, so the pointer is unused.
    let zeros = unsafe { _mm_maskz_loadu_ps(0xf0, core::ptr::null()) };
    // SAFETY: output contains four writable lanes.
    unsafe { _mm_storeu_ps(output.as_mut_ptr(), zeros) };
    assert_eq!(output, [0.0; 4]);
    // SAFETY: the mask has no active scalar lane, so it does not read this pointer.
    let scalar: [f32; 4] = unsafe {
        core::mem::transmute(_mm_mask_load_ss(_mm_setr_ps(17.0, 19.0, 23.0, 29.0), 0xfe, core::ptr::null()))
    };
    assert_eq!(scalar, [17.0, 0.0, 0.0, 0.0]);
    println!("masked lanes verified");
}

#[cfg(not(target_arch = "x86_64"))]
fn main() {}
