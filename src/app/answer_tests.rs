use super::*;

impl App {
    /// Has the drives answer where the tabs are going and what has the name in the dialog shown.
    pub(super) fn answer(&mut self) -> Task<Message> {
        let mut answers: Vec<_> = self
            .tab_model
            .iter()
            .filter_map(|entity| {
                let visit = self.tab_model.data::<Tab>(entity)?.visiting.clone()?;
                let arrived = tab::Message::Arrived(visit.look_up());
                Some(Message::TabMessage(Some(entity), arrived))
            })
            .collect();
        let typed = self.dialog_pages.front().and_then(DialogPage::typed_name);
        if let Some(path) = typed.and_then(|typed| typed.path()) {
            let holder = NameHolder::of(&path);
            answers.push(Message::NameLookedUp(path, holder));
        }
        let tasks: Vec<_> = answers
            .into_iter()
            .map(|answer| self.update(answer))
            .collect();
        Task::batch(tasks)
    }

    /// Handles `message` and the answers to what it asks.
    pub(super) fn update_and_answer(&mut self, message: Message) -> Task<Message> {
        let task = self.update(message);
        Task::batch([task, self.answer()])
    }
}
