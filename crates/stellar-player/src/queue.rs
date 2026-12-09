use std::collections::VecDeque;
use stellar_graph::entity::EntityId;

#[derive(Debug, Default)]
pub struct Queue {
    current: Option<QueueCurrent>,
    next: VecDeque<QueueEntry>,
    previous: VecDeque<QueueEntry>,

    next_id: u32,
}

#[derive(Debug)]
pub enum QueueCurrent {
    Item { item: QueueItem },
    GroupItem { item: QueueItem, group_id: u32 },
}

#[derive(Debug)]
pub enum QueueEntry {
    Item(QueueItem),
    Group(QueueGroup),
}

#[derive(Debug)]
pub struct QueueItem {
    pub id: u32,
    pub entity: EntityId,
}

#[derive(Debug)]
pub struct QueueGroup {
    id: u32,
    items: VecDeque<QueueItem>,
}

#[derive(Debug)]
pub enum QueueEntryRequest {
    Item(QueueItemRequest),
    Group(QueueGroupRequest),
}

#[derive(Debug)]
pub struct QueueItemRequest {
    pub entity: EntityId,
}

#[derive(Debug)]
pub struct QueueGroupRequest {
    pub items: Vec<QueueItemRequest>,
}

pub enum Position {
    Entry { entry: u32 },
    Group { group: u32, entry: u32 },
}

impl Queue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn play(&mut self, entry: QueueEntryRequest) -> Result<(), anyhow::Error> {
        let entry = entry.create(|| self.next_id());

        match entry {
            QueueEntry::Item(item) => {
                // Move the current item to previous
                self.move_current_to_previous();
                debug_assert!(self.current.is_none());

                self.current = Some(QueueCurrent::Item { item });

                Ok(())
            }
            QueueEntry::Group(mut group) => {
                // Get the group's first item
                let Some(first) = group.items.pop_front() else {
                    anyhow::bail!("Group is empty");
                };

                // Move the current item to previous
                self.move_current_to_previous();
                debug_assert!(self.current.is_none());

                // Set the current item to group's first item
                self.current = Some(QueueCurrent::GroupItem {
                    item: first,
                    group_id: group.id,
                });

                // If the group is not empty, queue the rest of the group at the front
                if !group.items.is_empty() {
                    self.next.push_front(QueueEntry::Group(group));
                }

                Ok(())
            }
        }
    }

    pub fn queue_front(&mut self, entry: QueueEntryRequest) {
        let entry = entry.create(|| self.next_id());
        self.next.push_front(entry);

        if self.current.is_none() {
            self.skip_next();
        }
    }

    pub fn queue_back(&mut self, entry: QueueEntryRequest) {
        let entry = entry.create(|| self.next_id());
        self.next.push_back(entry);

        if self.current.is_none() {
            self.skip_next();
        }
    }

    pub fn skip_next(&mut self) {
        // Move the current item to previous
        self.move_current_to_previous();
        debug_assert!(self.current.is_none());

        let Some(next) = self.next.pop_front() else {
            return;
        };

        match next {
            QueueEntry::Item(item) => {
                self.current = Some(QueueCurrent::Item { item });
            }
            QueueEntry::Group(mut group) => {
                // Get the group's first item
                let Some(first) = group.items.pop_front() else {
                    // Group is empty, try again
                    return self.skip_next();
                };

                // Set the current item to group's first item
                self.current = Some(QueueCurrent::GroupItem {
                    item: first,
                    group_id: group.id,
                });

                // If the group is not empty, re-queue the rest of the group at the front
                if !group.items.is_empty() {
                    self.next.push_front(QueueEntry::Group(group));
                }
            }
        }
    }

    pub fn skip_previous(&mut self) {
        // Move the current item to next
        self.move_current_to_next();
        debug_assert!(self.current.is_none());

        let Some(previous) = self.previous.pop_back() else {
            return;
        };

        match previous {
            QueueEntry::Item(item) => {
                self.current = Some(QueueCurrent::Item { item });
            }
            QueueEntry::Group(mut group) => {
                // Get the group's last item
                let Some(last) = group.items.pop_back() else {
                    // Group is empty, try again
                    return self.skip_previous();
                };

                // Set the current item to group's last item
                self.current = Some(QueueCurrent::GroupItem {
                    item: last,
                    group_id: group.id,
                });

                // If the group is not empty, re-queue the rest of the group at the back
                if !group.items.is_empty() {
                    self.previous.push_back(QueueEntry::Group(group));
                }
            }
        }
    }

    pub fn remove(&mut self, position: Position) {
        //
    }

    pub fn move_before(&mut self, entry: u32, before: Position) {
        //
    }

    pub fn move_after(&mut self, entry: u32, after: Position) {
        //
    }

    pub fn dissolve_group(&mut self, group: u32) {
        //
    }

    pub fn current_item(&self) -> Option<&QueueItem> {
        match &self.current {
            Some(QueueCurrent::Item { item }) => Some(item),
            Some(QueueCurrent::GroupItem { item, .. }) => Some(item),
            None => None,
        }
    }

    pub fn next_item(&self) -> Option<&QueueItem> {
        match self.next.front() {
            Some(QueueEntry::Item(item)) => Some(item),
            Some(QueueEntry::Group(group)) => group.items.front(),
            None => None,
        }
    }

    fn next_id(&mut self) -> u32 {
        let next_id = self.next_id;
        self.next_id += 1;
        next_id
    }

    fn move_current_to_previous(&mut self) {
        let Some(current) = self.current.take() else {
            return;
        };

        match current {
            QueueCurrent::Item { item } => {
                self.previous.push_back(QueueEntry::Item(item));
            }
            QueueCurrent::GroupItem { item, group_id } => {
                // Get the last previous item
                let previous = self.previous.back_mut();

                // If the last previous item is the same group, add to it
                if let Some(QueueEntry::Group(group)) = previous
                    && group.id == group_id
                {
                    group.items.push_back(item);
                } else {
                    // Otherwise, add a new group
                    self.previous.push_back(QueueEntry::Group(QueueGroup {
                        id: group_id,
                        items: VecDeque::from([item]),
                    }));
                }
            }
        }
    }

    fn move_current_to_next(&mut self) {
        let Some(current) = self.current.take() else {
            return;
        };

        match current {
            QueueCurrent::Item { item } => {
                self.next.push_front(QueueEntry::Item(item));
            }
            QueueCurrent::GroupItem { item, group_id } => {
                // Get the first next item
                let next = self.next.front_mut();

                // If the first next item is the same group, add to it
                if let Some(QueueEntry::Group(group)) = next
                    && group.id == group_id
                {
                    group.items.push_front(item);
                } else {
                    // Otherwise, add a new group
                    self.next.push_front(QueueEntry::Group(QueueGroup {
                        id: group_id,
                        items: VecDeque::from([item]),
                    }));
                }
            }
        }
    }
}

impl QueueEntryRequest {
    fn create(self, next_id: impl FnMut() -> u32) -> QueueEntry {
        match self {
            QueueEntryRequest::Item(item_request) => QueueEntry::Item(item_request.create(next_id)),
            QueueEntryRequest::Group(group_request) => {
                QueueEntry::Group(group_request.create(next_id))
            }
        }
    }
}

impl QueueItemRequest {
    fn create(self, mut next_id: impl FnMut() -> u32) -> QueueItem {
        QueueItem {
            id: next_id(),
            entity: self.entity,
        }
    }
}

impl QueueGroupRequest {
    fn create(self, mut next_id: impl FnMut() -> u32) -> QueueGroup {
        QueueGroup {
            id: next_id(),
            items: self
                .items
                .into_iter()
                .map(|item| item.create(|| next_id()))
                .collect(),
        }
    }
}
