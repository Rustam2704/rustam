use rustam_proto::Resize;
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};

pub struct Pty {
    pub master: File,
    pub slave: File,
    pub size: Resize,
    pending: VecDeque<Vec<u8>>,
    offset: usize,
}
impl Pty {
    pub fn open(size: Resize) -> io::Result<Self> {
        let ws = winsize(&size)?;
        let mut master = -1;
        let mut slave = -1;
        // SAFETY: openpty writes two valid descriptors on success; ws points to initialized memory.
        if unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                &ws,
            )
        } < 0
        {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: successful openpty returned distinct owned descriptors.
        let master = unsafe { File::from_raw_fd(master) };
        // SAFETY: successful openpty returned distinct owned descriptors.
        let slave = unsafe { File::from_raw_fd(slave) };
        let flags = fcntl_getfl(&master)?;
        fcntl_setfl(&master, flags | OFlags::NONBLOCK)?;
        // `openpty` gives descriptors that pass through exec. The program gets the terminal as its three standard
        // descriptors only: neither end goes to it, or to what it starts, under another number.
        for end in [&master, &slave] {
            rustix::io::fcntl_setfd(end, rustix::io::fcntl_getfd(end)? | rustix::io::FdFlags::CLOEXEC)?;
        }
        Ok(Self {
            master,
            slave,
            size,
            pending: VecDeque::new(),
            offset: 0,
        })
    }
    pub fn resize(&mut self, size: Resize) -> io::Result<()> {
        if size == self.size {
            return Ok(());
        }
        let ws = winsize(&size)?;
        // SAFETY: TIOCSWINSZ reads the initialized ws from a live pty descriptor.
        if unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ, &ws) } < 0 {
            return Err(io::Error::last_os_error());
        }
        self.size = size;
        Ok(())
    }
    pub fn queue(&mut self, bytes: Vec<u8>) -> io::Result<()> {
        if !bytes.is_empty() {
            self.pending.push_back(bytes);
        }
        self.flush()
    }
    pub fn flush(&mut self) -> io::Result<()> {
        while let Some(front) = self.pending.front() {
            match (&self.master).write(&front[self.offset..]) {
                Ok(0) => break,
                Ok(n) => {
                    self.offset += n;
                    if self.offset == front.len() {
                        self.pending.pop_front();
                        self.offset = 0;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
    pub fn read_available(&mut self, mut consume: impl FnMut(&[u8])) -> io::Result<bool> {
        let mut buf = [0u8; 16384];
        loop {
            match (&self.master).read(&mut buf) {
                Ok(0) => return Ok(false),
                Ok(n) => consume(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(true),
                Err(e) if e.raw_os_error() == Some(libc::EIO) => return Ok(false),
                Err(e) => return Err(e),
            }
        }
    }
}
fn winsize(size: &Resize) -> io::Result<libc::winsize> {
    if [size.cols, size.rows, size.cell_w, size.cell_h].contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "zero pty dimension",
        ));
    }
    let x = u16::try_from(u32::from(size.cols) * u32::from(size.cell_w))
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "pty width overflow"))?;
    let y = u16::try_from(u32::from(size.rows) * u32::from(size.cell_h))
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "pty height overflow"))?;
    Ok(libc::winsize {
        ws_row: size.rows,
        ws_col: size.cols,
        ws_xpixel: x,
        ws_ypixel: y,
    })
}
