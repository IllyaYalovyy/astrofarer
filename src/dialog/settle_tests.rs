use super::*;

impl App {
    /// Runs `task` and what follows from its messages to the end.
    pub(super) fn settle(&mut self, task: Task<Message>) {
        for message in ask::messages_of(task) {
            self.update_and_settle(message);
        }
    }

    /// Handles `message` and everything that follows from it.
    pub(super) fn update_and_settle(&mut self, message: Message) {
        let task = self.update(message);
        self.settle(task);
    }
}
