// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-multiplayer-rooms`: how messages of a room are put into bytes.

use super::MessageType;

/// Big-endian fields, strings and lists with a 32-bit length.
///
/// Reading past the end is not an error by itself: this field and all after it are 0 or empty, and [`Packet::is_valid`]
/// says so. A room has to answer clients of other versions, whose messages may be shorter.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Packet {
    pub data: Vec<u8>,
    read: usize,
    failed: bool,
}

/// What can be put into a [`Packet`].
pub trait Field: Sized {
    fn put(&self, packet: &mut Packet);
    fn get(packet: &mut Packet) -> Self;
}

impl Packet {
    pub fn new(message: MessageType) -> Self {
        Self::default().with(&(message as u8))
    }
    /// To read the fields after the type of the message.
    pub fn after_type(data: &[u8]) -> Self {
        Self { data: data.to_vec(), read: 1, failed: false }
    }
    pub fn with(mut self, field: &impl Field) -> Self {
        self.put(field);
        self
    }
    pub fn put(&mut self, field: &impl Field) {
        field.put(self);
    }
    pub fn get<T: Field>(&mut self) -> T {
        T::get(self)
    }
    pub fn skip(&mut self, bytes: usize) {
        self.read = self.read.saturating_add(bytes);
    }
    pub fn is_valid(&self) -> bool {
        !self.failed
    }
    pub fn is_at_end(&self) -> bool {
        self.read >= self.data.len()
    }
    fn take(&mut self, bytes: usize) -> Option<&[u8]> {
        let range = self.read..self.read.saturating_add(bytes);
        self.failed |= range.end > self.data.len();
        if self.failed {
            return None;
        }
        self.read = range.end;
        self.data.get(range)
    }
}

macro_rules! numbers {
    ($to:ident $from:ident: $($number:ty)*) => {$(
        impl Field for $number {
            fn put(&self, packet: &mut Packet) {
                packet.data.extend_from_slice(&self.$to());
            }
            fn get(packet: &mut Packet) -> Self {
                packet.take(size_of::<Self>()).map_or(Default::default(), |bytes| Self::$from(bytes.try_into().unwrap()))
            }
        }
    )*};
}
numbers!(to_be_bytes from_be_bytes: u8 i8 u16 i16 u32 i32 u64 i64);
// The C++ does not turn these around.
numbers!(to_ne_bytes from_ne_bytes: f32 f64);

impl Field for bool {
    fn put(&self, packet: &mut Packet) {
        u8::from(*self).put(packet);
    }
    fn get(packet: &mut Packet) -> Self {
        u8::get(packet) != 0
    }
}

impl Field for String {
    fn put(&self, packet: &mut Packet) {
        (self.len() as u32).put(packet);
        packet.data.extend_from_slice(self.as_bytes());
    }
    fn get(packet: &mut Packet) -> Self {
        let length = u32::get(packet) as usize;
        packet.take(length).map_or_else(String::new, |bytes| String::from_utf8_lossy(bytes).into_owned())
    }
}

impl<T: Field> Field for Vec<T> {
    fn put(&self, packet: &mut Packet) {
        (self.len() as u32).put(packet);
        self.iter().for_each(|item| item.put(packet));
    }
    /// Empty if the packet ends before the list does. Its length is not to be trusted: the C++ allocates that much.
    fn get(packet: &mut Packet) -> Self {
        let mut list = Vec::new();
        for _ in 0..u32::get(packet) {
            list.push(T::get(packet));
            if packet.failed {
                return Vec::new();
            }
        }
        list
    }
}

impl<T: Field, const N: usize> Field for [T; N] {
    fn put(&self, packet: &mut Packet) {
        self.iter().for_each(|item| item.put(packet));
    }
    fn get(packet: &mut Packet) -> Self {
        std::array::from_fn(|_| T::get(packet))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_have_the_layout_of_the_cpp() {
        let packet = Packet::default()
            .with(&true)
            .with(&-2i8)
            .with(&0x1234u16)
            .with(&-2i32)
            .with(&0x0123_4567_89AB_CDEFu64)
            .with(&1.5f32)
            .with(&"hej".to_owned())
            .with(&vec![String::new(), "a".to_owned()])
            .with(&[1u8, 2, 3]);
        let mut expected = b"\x01\xFE\x12\x34\xFF\xFF\xFF\xFE\x01\x23\x45\x67\x89\xAB\xCD\xEF".to_vec();
        expected.extend(1.5f32.to_ne_bytes());
        expected.extend(b"\0\0\0\x03hej\0\0\0\x02\0\0\0\0\0\0\0\x01a\x01\x02\x03");
        assert_eq!(packet.data, expected);

        let mut packet = packet;
        assert!(packet.get::<bool>());
        assert_eq!(packet.get::<i8>(), -2);
        assert_eq!(packet.get::<u16>(), 0x1234);
        assert_eq!(packet.get::<i32>(), -2);
        assert_eq!(packet.get::<u64>(), 0x0123_4567_89AB_CDEF);
        assert_eq!(packet.get::<f32>(), 1.5);
        assert_eq!(packet.get::<String>(), "hej");
        assert_eq!(packet.get::<Vec<String>>(), ["", "a"]);
        assert!(!packet.is_at_end());
        assert_eq!(packet.get::<[u8; 3]>(), [1, 2, 3]);
        assert!(packet.is_at_end() && packet.is_valid());
    }

    #[test]
    fn lengths_beyond_the_end_give_nothing() {
        let endless = [&[9][..], &[0xFF; 4], b"abcdef"].concat();
        let mut packet = Packet::after_type(&endless);
        assert_eq!(packet.get::<String>(), "");
        // One failure and nothing can be read any more, though there are bytes left.
        assert_eq!(packet.get::<u8>(), 0);
        assert!(!packet.is_valid());
        assert!(Packet::after_type(&endless).get::<Vec<u8>>().is_empty());
        assert_eq!(Packet::after_type(&[]).get::<u32>(), 0);
        let mut packet = Packet::after_type(&endless);
        packet.skip(usize::MAX);
        assert_eq!(packet.get::<u8>(), 0);
    }
}
