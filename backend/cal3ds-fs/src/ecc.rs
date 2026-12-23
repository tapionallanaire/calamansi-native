// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-hw-crypto`: Console crypto: AES key slots, CCM, RSA, sect233r1 ECC and console-unique data.
//!
//! ECDSA and ECDH on sect233r1.

use crate::aes_keys;
use crate::rsa::low_bytes;
use num_bigint::BigUint;
use sha2::{Digest, Sha256};
use std::fmt;

pub const INT_SIZE: usize = 0x1E;
pub type Scalar = [u8; INT_SIZE];

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PrivateKey(pub Scalar);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PublicKey {
    pub x: Scalar,
    pub y: Scalar,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Signature {
    pub r: Scalar,
    pub s: Scalar,
}

impl PrivateKey {
    pub fn generate() -> Self {
        Self(scalar(&random_exponent(&order())))
    }
    /// `fix_up` reduces a key that is larger than the order: the library that made the keys of the consoles
    /// did not keep them below it.
    pub fn new(x: &[u8], fix_up: bool) -> Self {
        let mut x = BigUint::from_bytes_be(x);
        if fix_up {
            x %= order();
        }
        Self(scalar(&x))
    }
    pub fn public(&self) -> PublicKey {
        self.exponent();
        let Point { x, y } = Point::G.multiply(&self.0).unwrap_or(Point { x: ZERO, y: ZERO });
        PublicKey { x: to_bytes(x), y: to_bytes(y) }
    }
    /// Over the SHA-256 of `data`.
    pub fn sign(&self, data: &[u8]) -> Signature {
        let (order, private, hash) = (order(), self.exponent(), message_number(data));
        loop {
            let k = random_exponent(&order);
            let Some(point) = Point::G.multiply(&scalar(&k)) else { continue };
            let Some(inverse) = k.modinv(&order) else { continue };
            let r = BigUint::from_bytes_be(&to_bytes(point.x)) % &order;
            let s = inverse * (&private * &r + &hash) % &order;
            if r != BigUint::ZERO && s != BigUint::ZERO {
                return Signature { r: scalar(&r), s: scalar(&s) };
            }
        }
    }
    /// The x coordinate of the shared point, without the cofactor; zeros if `other` is not on the curve.
    pub fn agree(&self, other: &PublicKey) -> Vec<u8> {
        let Some(point) = Point::decode(other) else {
            log::error!("ECDH agreement failed");
            return vec![0; INT_SIZE];
        };
        point.multiply(&self.0).map_or([0; INT_SIZE], |shared| to_bytes(shared.x)).to_vec()
    }

    fn exponent(&self) -> BigUint {
        let x = BigUint::from_bytes_be(&self.0);
        if x == BigUint::ZERO || x >= order() {
            log::error!("Failed to verify ECC private key");
        }
        x
    }
}
/// Without the key.
impl fmt::Debug for PrivateKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PrivateKey(..)")
    }
}
impl PublicKey {
    pub fn from_bytes(xy: &[u8; INT_SIZE * 2]) -> Self {
        let (x, y) = halves(xy);
        Self { x, y }
    }
    pub fn to_bytes(&self) -> [u8; INT_SIZE * 2] {
        joined(&self.x, &self.y)
    }
    /// False as well if the key is not a point of the curve.
    pub fn verify(&self, data: &[u8], signature: &Signature) -> bool {
        let order = order();
        let (r, s) = (BigUint::from_bytes_be(&signature.r), BigUint::from_bytes_be(&signature.s));
        let in_range = |value: &BigUint| *value != BigUint::ZERO && *value < order;
        let Some(public) = Point::decode(self).filter(|_| in_range(&r) && in_range(&s)) else { return false };
        let Some(inverse) = s.modinv(&order) else { return false };
        let ours = Point::G.multiply(&scalar(&(message_number(data) * &inverse % &order)));
        let theirs = public.multiply(&scalar(&(&r * inverse % &order)));
        add(ours, theirs).is_some_and(|sum| BigUint::from_bytes_be(&to_bytes(sum.x)) % &order == r)
    }
}
impl Signature {
    pub fn from_bytes(rs: &[u8; INT_SIZE * 2]) -> Self {
        let (r, s) = halves(rs);
        Self { r, s }
    }
    pub fn to_bytes(&self) -> [u8; INT_SIZE * 2] {
        joined(&self.r, &self.s)
    }
}
/// From the user's key file.
pub fn root_public_key() -> Option<PublicKey> {
    aes_keys::keys().root_public_key()
}

fn halves(both: &[u8; INT_SIZE * 2]) -> (Scalar, Scalar) {
    (std::array::from_fn(|i| both[i]), std::array::from_fn(|i| both[INT_SIZE + i]))
}
fn joined(first: &Scalar, second: &Scalar) -> [u8; INT_SIZE * 2] {
    std::array::from_fn(|i| if i < INT_SIZE { first[i] } else { second[i - INT_SIZE] })
}

fn order() -> BigUint {
    BigUint::from_bytes_be(&ORDER)
}
fn scalar(value: &BigUint) -> Scalar {
    low_bytes(value, INT_SIZE).try_into().expect("low_bytes returns the length asked for")
}
/// The leftmost bits of the hash, as many as the order has.
fn message_number(data: &[u8]) -> BigUint {
    BigUint::from_bytes_be(&Sha256::digest(data)) >> (256 - M)
}
/// Between 1 and `order - 1`.
fn random_exponent(order: &BigUint) -> BigUint {
    loop {
        let mut bytes = [0; INT_SIZE];
        random_bytes(&mut bytes);
        bytes[0] &= 1; // The order has 233 bits, so about half of the tries fit.
        let value = BigUint::from_bytes_be(&bytes);
        if value != BigUint::ZERO && value < *order {
            return value;
        }
    }
}

/// From the operating system. Ends the program if it has none: a guessable key is worse.
pub(crate) fn random_bytes(out: &mut [u8]) {
    #[cfg(windows)]
    {
        #[link(name = "bcryptprimitives", kind = "raw-dylib")]
        unsafe extern "system" {
            fn ProcessPrng(data: *mut u8, len: usize) -> i32;
        }
        // SAFETY: the pointer and the length are those of `out`.
        assert_ne!(unsafe { ProcessPrng(out.as_mut_ptr(), out.len()) }, 0, "no random numbers");
    }
    #[cfg(not(windows))]
    {
        use std::io::Read;
        std::fs::File::open("/dev/urandom").and_then(|mut file| file.read_exact(out)).expect("no random numbers");
    }
}

// The field GF(2^233) with the modulus x^233 + x^74 + 1. Element: bit i is the coefficient of x^i.

const M: u32 = 233;
type Element = [u64; 4];
const ZERO: Element = [0; 4];
const TOP_BITS: u32 = M % 64;

fn from_bytes(bytes: &Scalar) -> Option<Element> {
    let mut out = ZERO;
    for (i, byte) in bytes.iter().rev().enumerate() {
        out[i / 8] |= u64::from(*byte) << (i % 8 * 8);
    }
    (out[3] >> TOP_BITS == 0).then_some(out)
}
fn to_bytes(element: Element) -> Scalar {
    std::array::from_fn(|i| {
        let i = INT_SIZE - 1 - i;
        (element[i / 8] >> (i % 8 * 8)) as u8
    })
}
fn plus(a: Element, b: Element) -> Element {
    std::array::from_fn(|i| a[i] ^ b[i])
}
fn times(a: Element, b: Element) -> Element {
    let mut product = [0; 8];
    for bit in 0..64 {
        for (i, word) in a.iter().enumerate() {
            // All ones if the bit is set.
            let mask = (word >> bit & 1).wrapping_neg();
            for (j, other) in b.iter().enumerate() {
                product[i + j] ^= other << bit & mask;
                product[i + j + 1] ^= other >> 1 >> (63 - bit) & mask;
            }
        }
    }
    reduce(product)
}
fn squared(a: Element) -> Element {
    /// A zero between any two bits.
    fn spread(half: u64) -> u64 {
        let mut x = half & 0xFFFF_FFFF;
        x = (x | x << 16) & 0x0000_FFFF_0000_FFFF;
        x = (x | x << 8) & 0x00FF_00FF_00FF_00FF;
        x = (x | x << 4) & 0x0F0F_0F0F_0F0F_0F0F;
        x = (x | x << 2) & 0x3333_3333_3333_3333;
        (x | x << 1) & 0x5555_5555_5555_5555
    }
    reduce(std::array::from_fn(|i| spread(a[i / 2] >> (i % 2 * 32))))
}
fn reduce(mut c: [u64; 8]) -> Element {
    for i in (4..8).rev() {
        let word = c[i];
        c[i - 4] ^= word << 23;
        c[i - 3] ^= word >> 41 ^ word << 33;
        c[i - 2] ^= word >> 31;
    }
    let high = c[3] >> TOP_BITS;
    [c[0] ^ high, c[1] ^ high << 10, c[2], c[3] & ((1 << TOP_BITS) - 1)]
}
/// `a` to the power of 2^233 - 2 (Itoh and Tsujii). Zero for zero.
fn inverse(a: Element) -> Element {
    // `power` is a^(2^n - 1); n follows the bits of 232 from the top.
    let (mut power, mut n) = (a, 1);
    for bit in (0..7).rev() {
        let half = power;
        for _ in 0..n {
            power = squared(power);
        }
        power = times(power, half);
        n *= 2;
        if (M - 1) >> bit & 1 != 0 {
            power = times(squared(power), a);
            n += 1;
        }
    }
    squared(power)
}

// The curve y^2 + xy = x^3 + x^2 + B. `None` is the point at infinity.

const B: Element = [0x81FE_115F_7D8F_90AD, 0x213B_333B_20E9_CE42, 0x332C_7F8C_0923_BB58, 0x0000_0066_647E_DE6C];
/// Of the generator, a prime.
const ORDER: Scalar = [
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x13, 0xE9, 0x74, 0xE7,
    0x2F, 0x8A, 0x69, 0x22, 0x03, 0x1D, 0x26, 0x03, 0xCF, 0xE0, 0xD7,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Point {
    x: Element,
    y: Element,
}
impl Point {
    const G: Self = Self {
        x: [0xF8F8_EB73_71FD_558B, 0x5FEF_65BC_391F_8B36, 0x8313_BB21_39F1_BB75, 0x0000_00FA_C9DF_CBAC],
        y: [0x3671_6F7E_01F8_1052, 0xBF8A_0BEF_F867_A7CA, 0x0335_0678_E585_28BE, 0x0000_0100_6A08_A419],
    };

    fn decode(key: &PublicKey) -> Option<Self> {
        let (x, y) = (from_bytes(&key.x)?, from_bytes(&key.y)?);
        let left = times(y, plus(y, x));
        let right = plus(times(squared(x), plus(x, [1, 0, 0, 0])), B);
        (left == right).then_some(Self { x, y })
    }
    fn doubled(self) -> Option<Self> {
        if self.x == ZERO {
            return None;
        }
        let slope = plus(times(self.y, inverse(self.x)), self.x);
        let x = plus(plus(squared(slope), slope), [1, 0, 0, 0]);
        Some(Self { x, y: plus(plus(squared(self.x), times(slope, x)), x) })
    }
    /// The scalar is not reduced: a point of a peer need not be in the subgroup of the order.
    // ponytail: affine, an inversion per step, a few ms per product; projective coordinates if that ever shows.
    fn multiply(self, scalar: &Scalar) -> Option<Self> {
        let mut sum: Option<Self> = None;
        for bit in 0..scalar.len() * 8 {
            sum = sum.and_then(Self::doubled);
            if scalar[bit / 8] << (bit % 8) & 0x80 != 0 {
                sum = add(sum, Some(self));
            }
        }
        sum
    }
}
fn add(a: Option<Point>, b: Option<Point>) -> Option<Point> {
    let (Some(p), Some(q)) = (a, b) else { return a.or(b) };
    if p.x == q.x {
        return if p.y == q.y { p.doubled() } else { None };
    }
    let slope = times(plus(p.y, q.y), inverse(plus(p.x, q.x)));
    let x = plus(plus(plus(plus(squared(slope), slope), p.x), q.x), [1, 0, 0, 0]);
    Some(Point { x, y: plus(plus(times(slope, plus(p.x, x)), x), p.y) })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::aes_keys::from_hex;

    // Vectors of Crypto++ through the functions of ecc.cpp, with keys made for the tests.
    const PRIVATE_1: &str = "00090e13181d22272c31363b2cbf784a77d03c1b4edd5942711bd45fe439";
    const PUBLIC_1: &str = "0033b4e452174634b0fdb8e171002ed60dd3f853dc0d5c76f4d1a57edf36006f6e846ce01eca67bf9b1d5ac3d6e7c27e4c7a8c55983874cb98ec00cb";
    const PRIVATE_2: &str = "0009121b242d363f48515a636c757e879099a2abb4bdc6cfd8e1eaf3fc05";
    const PUBLIC_2: &str = "00a0d60422eaa9cdff5f4197911b04377bd59b558987a670f67b08c75f1b01e5b0fe9c7257869b08510090ee33db21d025721ddea673ee788e764cd2";
    const SHARED: &str = "0069c295b89a359eb8493bc945cb4275257c71c5bc7d389818cd5990b629";
    const SIGNATURE_1: &str = "00a0b1898be2f62144f0eddf28ba068a7c4ddbeb613f8723d70f382f57c100c761d2bdea8327afddc2414afd8179cf3dab61a31d87fcde4cec8bde58";
    const SEVEN_G: &str = "01f7d14c8236367ed87eb63873c754bd8b7ec794d966b02e26c932b29f9c008f7c01df764b179486cfc7b5658c1829baf50af0dd42e822556f72ceea";
    const MINUS_G: &str = "00fac9dfcbac8313bb2139f1bb755fef65bc391f8b36f8f8eb7371fd558b01faa3d76fb58026bd59dc7493cbe0656e53c1782cfcce89840d700545d9";

    fn bytes<const N: usize>(hex: &str) -> [u8; N] {
        from_hex(hex).unwrap().try_into().unwrap()
    }
    fn private(hex: &str) -> PrivateKey {
        PrivateKey(bytes(hex))
    }
    fn public(hex: &str) -> PublicKey {
        PublicKey::from_bytes(&bytes(hex))
    }
    fn message() -> Vec<u8> {
        (0..100u32).map(|i| (i * 13 + 7) as u8).collect()
    }

    #[test]
    fn public_keys() {
        assert_eq!(private(PRIVATE_1).public(), public(PUBLIC_1));
        assert_eq!(private(PRIVATE_2).public(), public(PUBLIC_2));
        assert_eq!(PrivateKey::new(&[7], false).public(), public(SEVEN_G));
        assert_eq!(PrivateKey(scalar(&(order() - 1u8))).public(), public(MINUS_G));
        assert_eq!(PrivateKey(ORDER).public().to_bytes(), [0; 60]);
    }

    #[test]
    fn a_key_of_a_console_is_reduced() {
        let long: Vec<u8> = (0..32u32).map(|i| (i * 5 + 250) as u8).collect();
        assert_eq!(PrivateKey::new(&long, true), private(PRIVATE_1));
        assert_eq!(PrivateKey::new(&long, false).0, long[2..]);
    }

    #[test]
    fn agreement() {
        let shared = from_hex(SHARED).unwrap();
        assert_eq!(private(PRIVATE_1).agree(&public(PUBLIC_2)), shared);
        assert_eq!(private(PRIVATE_2).agree(&public(PUBLIC_1)), shared);
    }

    #[test]
    fn agreement_refuses_points_off_the_curve() {
        let good = public(PUBLIC_2);
        let (mut bad_y, mut high_x) = (good, good);
        bad_y.y[29] ^= 2;
        high_x.x[0] |= 2;
        for bad in [bad_y, high_x, PublicKey { x: [0; 30], y: [0; 30] }] {
            assert_eq!(private(PRIVATE_1).agree(&bad), [0; 30]);
        }
    }

    #[test]
    fn signatures() {
        let theirs = Signature::from_bytes(&bytes(SIGNATURE_1));
        assert!(public(PUBLIC_1).verify(&message(), &theirs));
        assert!(!public(PUBLIC_2).verify(&message(), &theirs));
        assert!(!public(PUBLIC_1).verify(b"another message", &theirs));

        let ours = private(PRIVATE_1).sign(&message());
        assert_ne!(ours, private(PRIVATE_1).sign(&message()), "a nonce was used twice");
        assert!(public(PUBLIC_1).verify(&message(), &ours));

        for bad in [Signature { r: [0; 30], ..ours }, Signature { s: [0; 30], ..ours }, Signature { s: ORDER, ..ours }]
        {
            assert!(!public(PUBLIC_1).verify(&message(), &bad));
        }
        // A missing root key was all zeros in the C++. Nothing may verify against it.
        assert!(!PublicKey { x: [0; 30], y: [0; 30] }.verify(&message(), &ours));
    }

    #[test]
    fn a_new_key_signs() {
        let (first, second) = (PrivateKey::generate(), PrivateKey::generate());
        assert_ne!(first, second);
        assert!(first.public().verify(b"text", &first.sign(b"text")));
        assert_eq!(first.agree(&second.public()), second.agree(&first.public()));
        assert_eq!(format!("{first:?}"), "PrivateKey(..)");
    }

    /// Against polynomial arithmetic on big integers.
    #[test]
    fn field_arithmetic() {
        fn number(element: Element) -> BigUint {
            BigUint::from_bytes_be(&to_bytes(element))
        }
        fn slow(a: Element, b: Element) -> BigUint {
            let modulus = (BigUint::from(1u8) << M) + (BigUint::from(1u8) << 74) + 1u8;
            let mut product =
                (0..u64::from(M)).filter(|i| number(b).bit(*i)).fold(BigUint::ZERO, |sum, i| sum ^ number(a) << i);
            while product.bits() > u64::from(M) {
                product ^= &modulus << (product.bits() - 1 - u64::from(M));
            }
            product
        }
        let full = [u64::MAX, u64::MAX, u64::MAX, (1 << TOP_BITS) - 1];
        let mut a = Point::G.x;
        for b in [Point::G.y, B, full, [1, 0, 0, 0], ZERO] {
            assert_eq!(number(times(a, b)), slow(a, b));
            assert_eq!(number(squared(b)), slow(b, b));
            assert_eq!(times(b, inverse(b)), if b == ZERO { ZERO } else { [1, 0, 0, 0] });
            a = plus(times(a, a), full);
        }
    }
}
