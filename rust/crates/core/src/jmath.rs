//! `java.lang.Math.exp` as HotSpot computes it, which depends on the JVM's CPU.
//!
//! Java's `Math.exp` is not correctly rounded and differs between platforms in the last bit
//! for a small share of inputs. Owner 509 replays an online-learning network over years of
//! bars, so those bits must be the ones of the JVM being replaced. The choice is explicit
//! and independent of the CPU the Rust code is built for.
//!
//! * aarch64 (the production server): there is no exp intrinsic, so HotSpot calls its copy
//!   of fdlibm, built without floating point contraction. `libm::exp` is the same
//!   algorithm.
//! * x86_64: ported from Intel's LIBM implementation, `libm/x86_64/e_exp.S` of Android bionic
//!   (tag android-8.0.0_r30).
//!
//! License of the ported routine:
//!
//! Copyright (c) 2014, Intel Corporation. All rights reserved.
//!
//! Redistribution and use in source and binary forms, with or without modification, are
//! permitted provided that the following conditions are met:
//!
//! * Redistributions of source code must retain the above copyright notice, this list of
//!   conditions and the following disclaimer.
//! * Redistributions in binary form must reproduce the above copyright notice, this list
//!   of conditions and the following disclaimer in the documentation and/or other materials
//!   provided with the distribution.
//! * Neither the name of Intel Corporation nor the names of its contributors may be used
//!   to endorse or promote products derived from this software without specific prior
//!   written permission.
//!
//! THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY
//! EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF
//! MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL
//! THE COPYRIGHT OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
//! SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT
//! OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
//! INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT
//! LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
//! OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

/// (tail of 2^(j/64), mantissa bits of 2^(j/64))
const TABLE: [(u64, u64); 64] = [
    (0x0000000000000000, 0x0000000000000000),
    (0x3cad7bbf0e03754d, 0x00002c9a3e778060),
    (0x3c8cd2523567f613, 0x000059b0d3158574),
    (0x3c60f74e61e6c861, 0x0000874518759bc8),
    (0x3c979aa65d837b6c, 0x0000b5586cf9890f),
    (0x3c3ebe3d702f9cd1, 0x0000e3ec32d3d1a2),
    (0x3ca3516e1e63bcd8, 0x00011301d0125b50),
    (0x3ca4c55426f0387b, 0x0001429aaea92ddf),
    (0x3ca9515362523fb6, 0x000172b83c7d517a),
    (0x3c8b898c3f1353bf, 0x0001a35beb6fcb75),
    (0x3c9aecf73e3a2f5f, 0x0001d4873168b9aa),
    (0x3c8a6f4144a6c38d, 0x0002063b88628cd6),
    (0x3c968efde3a8a894, 0x0002387a6e756238),
    (0x3c80472b981fe7f2, 0x00026b4565e27cdd),
    (0x3c82f7e16d09ab31, 0x00029e9df51fdee1),
    (0x3c8b3782720c0ab3, 0x0002d285a6e4030b),
    (0x3c834d754db0abb6, 0x000306fe0a31b715),
    (0x3c8fdd395dd3f84a, 0x00033c08b26416ff),
    (0x3ca12f8ccc187d29, 0x000371a7373aa9ca),
    (0x3ca7d229738b5e8b, 0x0003a7db34e59ff6),
    (0x3c859f48a72a4c6d, 0x0003dea64c123422),
    (0x3ca8b846259d9205, 0x0004160a21f72e29),
    (0x3c4363ed60c2ac12, 0x00044e086061892d),
    (0x3c6ecce1daa10379, 0x000486a2b5c13cd0),
    (0x3c7690cebb7aafb0, 0x0004bfdad5362a27),
    (0x3ca083cc9b282a09, 0x0004f9b2769d2ca6),
    (0x3ca509b0c1aae707, 0x0005342b569d4f81),
    (0x3c93350518fdd78e, 0x00056f4736b527da),
    (0x3c9063e1e21c5409, 0x0005ab07dd485429),
    (0x3c9432e62b64c035, 0x0005e76f15ad2148),
    (0x3ca0128499f08c0a, 0x0006247eb03a5584),
    (0x3c99f0870073dc06, 0x0006623882552224),
    (0x3c998d4d0da05571, 0x0006a09e667f3bcc),
    (0x3ca52bb986ce4786, 0x0006dfb23c651a2e),
    (0x3ca32092206f0dab, 0x00071f75e8ec5f73),
    (0x3ca061228e17a7a6, 0x00075feb564267c8),
    (0x3ca244ac461e9f86, 0x0007a11473eb0186),
    (0x3c65ebe1abd66c55, 0x0007e2f336cf4e62),
    (0x3c96fe9fbbff67d0, 0x00082589994cce12),
    (0x3c951f1414c801df, 0x000868d99b4492ec),
    (0x3c8db72fc1f0eab4, 0x0008ace5422aa0db),
    (0x3c7bf68359f35f44, 0x0008f1ae99157736),
    (0x3ca360ba9c06283c, 0x00093737b0cdc5e4),
    (0x3c95e8d120f962aa, 0x00097d829fde4e4f),
    (0x3c71affc2b91ce27, 0x0009c49182a3f090),
    (0x3c9b6d34589a2ebd, 0x000a0c667b5de564),
    (0x3c95277c9ab89880, 0x000a5503b23e255c),
    (0x3c8469846e735ab3, 0x000a9e6b5579fdbf),
    (0x3c8c1a7792cb3387, 0x000ae89f995ad3ad),
    (0x3ca22466dc2d1d96, 0x000b33a2b84f15fa),
    (0x3ca1112eb19505ae, 0x000b7f76f2fb5e46),
    (0x3c74ffd70a5fddcd, 0x000bcc1e904bc1d2),
    (0x3c736eae30af0cb3, 0x000c199bdd85529c),
    (0x3c84e08fd10959ac, 0x000c67f12e57d14b),
    (0x3c676b2c6c921968, 0x000cb720dcef9069),
    (0x3c93700936df99b3, 0x000d072d4a07897b),
    (0x3c74a385a63d07a7, 0x000d5818dcfba487),
    (0x3c8e5a50d5c192ac, 0x000da9e603db3285),
    (0x3c98bb731c4a9792, 0x000dfc97337b9b5e),
    (0x3c74b604603a88d3, 0x000e502ee78b3ff6),
    (0x3c916f2792094926, 0x000ea4afa2a490d9),
    (0x3c8ec3bc41aa2008, 0x000efa1bee615a27),
    (0x3c8a64a931d185ee, 0x000f50765b6e4540),
    (0x3c77893b4d91cd9d, 0x000fa7c1819e90d8),
];

const SHIFTER: f64 = f64::from_bits(0x4338000000000000);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JavaExp {
    Aarch64,
    X86_64,
}

impl JavaExp {
    /// The platform the production Java service runs on.
    pub const PRODUCTION: Self = Self::Aarch64;

    pub fn exp(self, x: f64) -> f64 {
        match self {
            Self::Aarch64 => libm::exp(x),
            Self::X86_64 => exp_x86_64(x),
        }
    }
}

fn exp_x86_64(x: f64) -> f64 {
    let inverse_step = f64::from_bits(0x40571547652b82fe); // 64 / ln 2
    let step_high = f64::from_bits(0x3f862e42fefa0000); // ln 2 / 64
    let step_low = f64::from_bits(0x3d1cf79abc9e3b3a);
    let half = f64::from_bits(0x3fdffffffffffffe);
    let c3 = (
        f64::from_bits(0x3f56c15ce3289860),
        f64::from_bits(0x3fa55555555b9e25),
    );
    let c4 = (
        f64::from_bits(0x3f811115c090cf0f),
        f64::from_bits(0x3fc5555555548ba1),
    );

    let top = ((x.to_bits() >> 48) & 0x7fff) as i64;
    if top < 15504 {
        return x + 1.0; // |x| < 2^-54
    }
    if top > 16527 {
        return libm::exp(x); // |x| >= 1024, infinity or NaN: no rounding freedom left
    }
    let shifted = x * inverse_step + SHIFTER;
    let n = shifted - SHIFTER;
    let r = (x - n * step_high) - n * step_low;
    let k = shifted.to_bits() as u32;
    let exponent = (k as i32) >> 6;
    if !(-894..=1022).contains(&exponent) {
        // Results near overflow or underflow use a separate Intel path, not ported: the
        // sigmoid that calls this is saturated there.
        return libm::exp(x);
    }
    let (tail, mantissa) = TABLE[(k & 63) as usize];
    let scale = f64::from_bits(mantissa | (((u64::from(k) & 0xffff_ffc0) + 0xffc0) << 46));

    let r2 = r * r;
    let r3 = r * r2;
    let r5 = r3 * r2;
    let low = (r + f64::from_bits(tail)) + r5 * (c4.0 + c3.0 * r);
    let y = (r3 * (c4.1 + c3.1 * r) + low) + r2 * half;
    y * scale + scale
}
