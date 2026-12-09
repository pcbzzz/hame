//! The redraw scheduler: anything that needs a frame asks for one, and requests made close
//! together become a single draw, at most 60 a second.

use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::Instant;

/// The shortest time between two draws.
const FRAME: Duration = Duration::from_micros(16_667);

/// Asks for frames. Cheap to clone.
#[derive(Clone)]
pub struct Frames {
    tx: mpsc::UnboundedSender<Instant>,
}

impl Frames {
    /// The requester, and the receiver of draws, which yields once per frame to draw.
    pub fn new() -> (Self, mpsc::Receiver<()>) {
        let (tx, mut requests) = mpsc::unbounded_channel::<Instant>();
        let (draw, draws) = mpsc::channel(1);

        tokio::spawn(async move {
            let mut last = Instant::now() - FRAME;
            while let Some(first) = requests.recv().await {
                let mut due = first;
                loop {
                    let at = due.max(last + FRAME);
                    tokio::select! {
                        request = requests.recv() => match request {
                            Some(request) => due = due.min(request),
                            None => return,
                        },
                        () = tokio::time::sleep_until(at) => break,
                    }
                }
                // Requests that arrived with the frame due are drawn by it.
                while requests.try_recv().is_ok() {}
                last = Instant::now();
                if draw.send(()).await.is_err() {
                    return;
                }
            }
        });

        (Self { tx }, draws)
    }

    /// Asks for a frame as soon as one may be drawn.
    pub fn request(&self) {
        let _ = self.tx.send(Instant::now());
    }

    /// Asks for a frame after `delay`, e.g. the next step of an animation. Pending requests
    /// merge into the earliest one, so an animation asks again each time it's drawn.
    pub fn request_in(&self, delay: Duration) {
        let _ = self.tx.send(Instant::now() + delay);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn requests_made_within_a_frame_draw_once_instead_of_once_each() {
        let (frames, mut draws) = Frames::new();

        for _ in 0..100 {
            frames.request();
        }
        draws.recv().await.unwrap();
        tokio::time::sleep(FRAME * 3).await;

        assert!(draws.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_later_request_doesnt_hold_back_an_earlier_one() {
        let (frames, mut draws) = Frames::new();
        let start = Instant::now();

        frames.request_in(Duration::from_secs(1));
        frames.request();
        draws.recv().await.unwrap();

        assert!(start.elapsed() < Duration::from_millis(100));
    }
}
