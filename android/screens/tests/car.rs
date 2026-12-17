//! What a car shows of the music, in `car.rs`.

use sixhz_screens::car::Shelves;
use sixhz_screens::library::{Library, Track};
use sixhz_screens::source::TrackId;
use std::sync::Arc;

fn shelves() -> Shelves {
    let track = |i: u32, title: &str, artist: &str, album: &str| Track {
        id: TrackId::new(format!("/m/{i}.flac")),
        title: title.into(),
        artist: artist.into(),
        album_artist: artist.into(),
        album: album.into(),
        number: i,
        added: i.into(),
        ..Default::default()
    };
    let lib = Library::new(vec![
        track(1, "Construção", "Chico Buarque", "Construção"),
        track(2, "Cotidiano", "Chico Buarque", "Construção"),
        track(3, "Águas de Março", "Elis Regina", "Elis"),
    ]);
    let last = lib.track(&TrackId::new("/m/3.flac")).unwrap().clone();
    Shelves {
        lib: Arc::new(lib),
        lists: Arc::new(vec![("Viagem".into(), vec![last])]),
    }
}

#[test]
fn the_rows_lead_to_the_tracks() {
    let s = shelves();
    let names = |id: &str| -> Vec<String> { s.children(id).into_iter().map(|r| r.title).collect() };
    assert_eq!(names("/"), ["Recentes", "Álbuns", "Artistas", "Playlists"]);
    assert_eq!(names("recents"), ["Elis", "Construção"]);
    assert_eq!(names("lists"), ["Viagem"]);
    let album = &s.children("albums")[0];
    assert!(album.opens);
    let rows = s.children(&album.id);
    assert_eq!(rows.len(), 3);
    let second = s.plays(&rows[2].id).unwrap();
    assert_eq!((second.start, second.tracks.len()), (1, 2));
    assert_eq!(second.tracks[1].title, "Cotidiano");
    let shuffled = s.plays(&rows[0].id).unwrap();
    assert!(shuffled.shuffled && shuffled.tracks.len() == 2);
    let chico = s.children("artists").remove(0);
    assert_eq!(names(&chico.id), ["Aleatório", "Construção"]);
    assert_eq!(s.plays(&chico.id).unwrap().tracks.len(), 2);
    assert!(s.children("nothing").is_empty() && s.plays("album\tgone").is_none());
    assert!(Shelves::default().children("/").is_empty());
}

#[test]
fn a_spoken_name_finds_its_music() {
    let s = shelves();
    let title = |words: &str| {
        s.asked(words)
            .map(|p| (p.tracks[0].title.clone(), p.tracks.len()))
    };
    let is = |words: &str, name: &str, n| assert_eq!(title(words), Some((name.into(), n)));
    is("viagem", "Águas de Março", 1);
    is("chico buarque", "Construção", 2);
    is("construcao", "Construção", 2);
    is("aguas de marco", "Águas de Março", 1);
    is("elis", "Águas de Março", 1);
    is("cotidiano chico", "Cotidiano", 1);
    assert_eq!(s.asked("").unwrap().tracks.len(), 3);
    assert!(s.asked("nada disso").is_none());
}
