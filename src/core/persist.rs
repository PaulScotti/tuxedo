use super::Store;
use super::outcome::StoreError;
use crate::todo::{self, Task};

impl Store {
    /// Persist the merged task list back to its owning live file or files.
    /// `@Personal` rows go to the configured personal file; every other row
    /// goes to the primary todo file. Completed rows follow the same rule and
    /// remain in their owning live file.
    pub(crate) fn persist(&mut self) -> Result<(), StoreError> {
        let (primary_body, personal_body) = self.partitioned_bodies();
        let previous_primary = self.last_disk.clone();

        todo::write_atomic(&self.file_path, &primary_body).map_err(StoreError::Write)?;

        if let Some(personal) = self.personal_file.as_mut() {
            if let Err(error) = todo::write_atomic(&personal.path, &personal_body) {
                let _ = todo::write_atomic(&self.file_path, &previous_primary);
                return Err(StoreError::Write(error));
            }
            personal.last_disk = personal_body;
        }

        self.last_disk = primary_body;
        Ok(())
    }

    /// Normalize an existing merged two-file store so every task is in the
    /// correct file. This is called once at TUI startup to migrate any
    /// `@Personal` rows still present in the primary file.
    pub fn ensure_personal_partition(&mut self) -> Result<bool, StoreError> {
        let Some(personal) = self.personal_file.as_ref() else {
            return Ok(false);
        };
        let (primary_body, personal_body) = self.partitioned_bodies();
        if primary_body == self.last_disk && personal_body == personal.last_disk {
            return Ok(false);
        }
        self.persist()?;
        Ok(true)
    }

    fn partitioned_bodies(&self) -> (String, String) {
        if self.personal_file.is_none() {
            return (todo::serialize(&self.tasks), String::new());
        }

        let mut primary = Vec::new();
        let mut personal = Vec::new();
        for task in &self.tasks {
            if is_personal(task) {
                personal.push(task.clone());
            } else {
                primary.push(task.clone());
            }
        }
        (todo::serialize(&primary), todo::serialize(&personal))
    }
}

fn is_personal(task: &Task) -> bool {
    task.contexts.iter().any(|context| context == "Personal")
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn store_with_personal(primary: &str, personal: &str) -> Store {
        let primary_path = crate::core::test_support::test_path();
        let personal_path = primary_path.with_file_name("personal_todo.txt");
        std::fs::write(&primary_path, primary).unwrap();
        std::fs::write(&personal_path, personal).unwrap();
        Store::open_sync_with_personal(
            primary_path,
            personal_path,
            primary.to_string(),
            personal.to_string(),
            "2026-05-06".into(),
        )
    }

    #[test]
    fn startup_partition_moves_personal_rows_out_of_primary() {
        let primary = "Work @Paul\nPrivate @Personal\n";
        let mut store = store_with_personal(primary, "Existing private @Personal\n");
        assert!(store.ensure_personal_partition().unwrap());

        let primary_body = std::fs::read_to_string(store.file_path()).unwrap();
        let personal_body = std::fs::read_to_string(store.personal_file_path().unwrap()).unwrap();
        assert_eq!(primary_body, "Work @Paul\n");
        assert!(personal_body.contains("Private @Personal"));
        assert!(personal_body.contains("Existing private @Personal"));
    }

    #[test]
    fn completion_stays_in_the_owning_live_file() {
        let mut store = store_with_personal("Work @Paul\n", "Private @Personal\n");
        assert!(matches!(
            store.toggle_complete(0),
            crate::core::CompleteOutcome::Completed { .. }
        ));
        assert!(matches!(
            store.toggle_complete(1),
            crate::core::CompleteOutcome::Completed { .. }
        ));

        let primary_body = std::fs::read_to_string(store.file_path()).unwrap();
        let personal_body = std::fs::read_to_string(store.personal_file_path().unwrap()).unwrap();
        assert!(primary_body.starts_with("x 2026-05-06 "));
        assert!(primary_body.contains("Work @Paul"));
        assert!(personal_body.starts_with("x 2026-05-06 "));
        assert!(personal_body.contains("Private @Personal"));
    }
}
