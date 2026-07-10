use crate::state::usr;

#[derive(Clone)]
pub enum ChangeEvent {
    Sys(ubiquisync_tables::watch::ChangeEvent),
    Usr(usr::ChangeEvent),
}
