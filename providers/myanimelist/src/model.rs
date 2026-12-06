use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Domain {
    Anime,
    Manga,
}

#[derive(Clone, Copy)]
pub enum Axis {
    Episode,
    Chapter,
    Volume,
}

#[derive(Deserialize)]
pub struct Viewer {
    pub id: u32,
    pub name: String,
    pub picture: Option<String>,
}

#[derive(Deserialize)]
pub struct Page {
    pub data: Vec<Entry>,
    pub paging: Paging,
}

#[derive(Deserialize)]
pub struct Paging {
    pub next: Option<String>,
}

#[derive(Deserialize)]
pub struct Entry {
    pub node: Media,
    pub list_status: ListStatus,
}

#[derive(Deserialize)]
pub struct Media {
    pub id: u32,
    pub title: String,
    pub status: Option<String>,
    pub media_type: Option<String>,
    pub synopsis: Option<String>,
    pub start_date: Option<String>,
    pub main_picture: Option<Picture>,
    #[serde(default)]
    pub genres: Vec<Genre>,
    pub num_episodes: Option<u32>,
    pub num_volumes: Option<u32>,
    pub num_chapters: Option<u32>,
    pub my_list_status: Option<ListStatus>,
}

#[derive(Deserialize)]
pub struct Picture {
    pub large: Option<String>,
    pub medium: Option<String>,
}

#[derive(Deserialize)]
pub struct Genre {
    pub name: String,
}

#[derive(Deserialize, Serialize)]
pub struct ListStatus {
    pub status: Option<String>,
    pub score: Option<u32>,
    #[serde(alias = "num_watched_episodes")]
    pub num_episodes_watched: Option<u32>,
    pub num_chapters_read: Option<u32>,
    pub num_volumes_read: Option<u32>,
    #[serde(rename = "is_rewatching", alias = "is_rereading")]
    pub repeating: Option<bool>,
    #[serde(rename = "num_times_rewatched", alias = "num_times_reread")]
    pub repeats: Option<u32>,
    pub start_date: Option<String>,
    pub finish_date: Option<String>,
    pub comments: Option<String>,
    pub updated_at: Option<String>,
}

impl Domain {
    pub const ALL: [Self; 2] = [Self::Anime, Self::Manga];

    pub fn slug(self) -> &'static str {
        match self {
            Self::Anime => "anime",
            Self::Manga => "manga",
        }
    }

    pub fn profile_id(self) -> &'static str {
        match self {
            Self::Anime => "episode-progress",
            Self::Manga => "chapter-volume-progress",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Anime => "Anime",
            Self::Manga => "Manga",
        }
    }

    pub fn axes(self) -> &'static [Axis] {
        match self {
            Self::Anime => &[Axis::Episode],
            Self::Manga => &[Axis::Chapter, Axis::Volume],
        }
    }

    pub fn fields(self, status: &str) -> String {
        let (totals, progress) = match self {
            Self::Anime => ("num_episodes", "num_episodes_watched"),
            Self::Manga => (
                "num_chapters,num_volumes",
                "num_chapters_read,num_volumes_read",
            ),
        };
        let flag = self.repeat_flag();
        let repeats = self.repeat_count();
        format!(
            "id,title,main_picture,synopsis,start_date,genres,media_type,status,{totals},\
             {status}{{status,score,{progress},{flag},{repeats},start_date,finish_date,comments,updated_at}}"
        )
    }

    pub fn repeat_flag(self) -> &'static str {
        match self {
            Self::Anime => "is_rewatching",
            Self::Manga => "is_rereading",
        }
    }

    pub fn repeat_count(self) -> &'static str {
        match self {
            Self::Anime => "num_times_rewatched",
            Self::Manga => "num_times_reread",
        }
    }
}

impl Axis {
    pub fn name(self) -> &'static str {
        match self {
            Self::Episode => "episode",
            Self::Chapter => "chapter",
            Self::Volume => "volume",
        }
    }

    pub fn parameter(self) -> &'static str {
        match self {
            Self::Episode => "num_watched_episodes",
            Self::Chapter => "num_chapters_read",
            Self::Volume => "num_volumes_read",
        }
    }

    pub fn progress(self, entry: &ListStatus) -> Option<u32> {
        match self {
            Self::Episode => entry.num_episodes_watched,
            Self::Chapter => entry.num_chapters_read,
            Self::Volume => entry.num_volumes_read,
        }
    }

    pub fn total(self, media: &Media) -> Option<u32> {
        match (self, media.status.as_deref()?) {
            (Self::Episode, "finished_airing") => media.num_episodes,
            (Self::Chapter, "finished" | "finished_publishing") => media.num_chapters,
            (Self::Volume, "finished" | "finished_publishing") => media.num_volumes,
            _ => None,
        }
        .filter(|&count| count > 0)
    }
}
