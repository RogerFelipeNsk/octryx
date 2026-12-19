//! Ring buffer de bytes com capacidade fixa para a saída recente do PTY.

use std::collections::VecDeque;

/// Buffer circular em memória que retém apenas os últimos `capacity` bytes inseridos.
#[derive(Debug, Clone)]
pub struct RingBuffer {
    capacity: usize,
    buf: VecDeque<u8>,
    total_written: u64,
}

impl RingBuffer {
    /// Cria um novo ring buffer com a capacidade máxima em bytes informada.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            buf: VecDeque::with_capacity(capacity),
            total_written: 0,
        }
    }

    /// Insere um bloco de bytes, descartando os bytes mais antigos se exceder a capacidade.
    pub fn push(&mut self, data: &[u8]) {
        self.total_written = self.total_written.saturating_add(data.len() as u64);

        if self.capacity == 0 || data.is_empty() {
            return;
        }

        if data.len() >= self.capacity {
            self.buf.clear();
            let start = data.len() - self.capacity;
            self.buf.extend(data[start..].iter().copied());
            return;
        }

        let excess = (self.buf.len() + data.len()).saturating_sub(self.capacity);
        if excess > 0 {
            self.buf.drain(..excess);
        }
        self.buf.extend(data.iter().copied());
    }

    /// Retorna uma cópia contígua dos bytes atualmente armazenados.
    #[must_use]
    pub fn snapshot(&self) -> Vec<u8> {
        self.buf.iter().copied().collect()
    }

    /// Quantidade de bytes atualmente retidos no buffer.
    #[must_use]
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    /// Indica se o buffer está vazio.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// Capacidade máxima configurada para o buffer.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Total acumulado de bytes que passaram pelo buffer desde a criação.
    #[must_use]
    pub fn total_written(&self) -> u64 {
        self.total_written
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_last_n_bytes() {
        let mut ring = RingBuffer::new(5);
        ring.push(b"abc");
        assert_eq!(ring.snapshot(), b"abc");
        ring.push(b"defg");
        assert_eq!(ring.snapshot(), b"cdefg");
        ring.push(b"12345678");
        assert_eq!(ring.snapshot(), b"45678");
        assert_eq!(ring.len(), 5);
        assert_eq!(ring.total_written(), 15);
    }

    #[test]
    fn zero_capacity_retains_nothing_but_counts_total() {
        let mut ring = RingBuffer::new(0);
        ring.push(b"hello");
        assert!(ring.is_empty());
        assert_eq!(ring.snapshot(), b"");
        assert_eq!(ring.total_written(), 5);
    }
}
