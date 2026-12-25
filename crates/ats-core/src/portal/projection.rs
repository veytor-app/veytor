//! The one place that decides what a portal session reads, from what proved it (ADR 0010
//! section 5, **A phone session is limited, in three tiers**).

use super::applications::PortalApplication;

/// The proof grade of a session together with the standing of its phone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadGrade {
    EmailLink,
    EnrolledPhone,
    /// Also every tier the decision does not name.
    UnenrolledPhone,
}

/// The application row a session of `grade` reads, or `None` when it reads none.
pub fn project(grade: ReadGrade, row: PortalApplication) -> Option<PortalApplication> {
    match grade {
        ReadGrade::EmailLink => Some(row),
        ReadGrade::EnrolledPhone => Some(PortalApplication {
            evaluation: None,
            ..row
        }),
        ReadGrade::UnenrolledPhone => None,
    }
}
