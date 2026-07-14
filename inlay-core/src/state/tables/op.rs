use crate::state::usr;

pub enum Op {
    Sys(ubiquisync_tables::op::Op),
    Usr(usr::Op),
}
