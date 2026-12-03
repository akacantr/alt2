use tokio::sync::watch;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadCommand {
    Running,
    Paused,
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct DownloadControl {
    sender: watch::Sender<DownloadCommand>,
}

impl DownloadControl {
    pub fn new() -> (Self, watch::Receiver<DownloadCommand>) {
        let (sender, receiver) = watch::channel(DownloadCommand::Running);
        (Self { sender }, receiver)
    }

    pub fn command(&self, command: DownloadCommand) {
        self.sender.send_replace(command);
    }
}

pub async fn wait_until_running(
    receiver: &mut watch::Receiver<DownloadCommand>,
) -> DownloadCommand {
    loop {
        let command = *receiver.borrow_and_update();
        match command {
            DownloadCommand::Running | DownloadCommand::Cancelled => return command,
            DownloadCommand::Paused => {}
        }
        if receiver.changed().await.is_err() {
            return DownloadCommand::Cancelled;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{wait_until_running, DownloadCommand, DownloadControl};

    #[tokio::test]
    async fn pause_resume_and_cancel_commands_are_observed() {
        let (control, mut receiver) = DownloadControl::new();
        control.command(DownloadCommand::Paused);
        let resume_control = control.clone();
        let resume = tokio::spawn(async move {
            tokio::task::yield_now().await;
            resume_control.command(DownloadCommand::Running);
        });
        assert_eq!(
            wait_until_running(&mut receiver).await,
            DownloadCommand::Running
        );
        resume.await.unwrap();
        control.command(DownloadCommand::Cancelled);
        assert_eq!(
            wait_until_running(&mut receiver).await,
            DownloadCommand::Cancelled
        );
    }
}
