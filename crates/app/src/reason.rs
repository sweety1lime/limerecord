//! Errors in words that help: what is wrong, and what to do about it. The originals are for the
//! log.

use std::io::ErrorKind;
use std::path::{Component, Path, Prefix};
use std::time::Duration;

use limerecord_engine::Error;
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
    DXGI_ERROR_DRIVER_INTERNAL_ERROR, DXGI_ERROR_NOT_CURRENTLY_AVAILABLE, DXGI_ERROR_UNSUPPORTED,
};

/// One or two sentences, short enough for a notice with another one behind them.
pub fn explain(error: &Error) -> String {
    let text = match error {
        Error::NoRoom {
            folder,
            free,
            needed,
        } => {
            let (disk, free, needed) = (disk(folder), size(*free, false), size(*needed, true));
            return format!("{disk} свободно {free}, а нужно {needed}. Освободи место.");
        }
        Error::NothingYet => "Экран ещё не записывается. Попробуй через пару секунд.",
        Error::Stopped => "Запись экрана прервалась.",
        Error::NoMonitor(0) => "Windows не видит ни одного монитора.",
        Error::NoMonitor(number) => {
            return format!("Монитор {number}, выбранный в настройках, не подключён.");
        }
        Error::Encoder { asked: true, .. } => {
            "Видеокарта не может записывать в выбранном формате видео. Верни в настройках \
             «Подобрать по видеокарте»."
        }
        Error::Encoder { asked: false, .. } => {
            "Видеокарта не может сжимать видео. Обнови её драйвер."
        }
        Error::Screen(e) if e.code() == DXGI_ERROR_NOT_CURRENTLY_AVAILABLE => {
            "Экран уже записывает слишком много программ. Закрой одну из них."
        }
        // Laptops with two cards: the monitor belongs to the one that saves power.
        Error::Screen(e) if e.code() == DXGI_ERROR_UNSUPPORTED => {
            "Windows не отдаёт изображение этой видеокарте. Выбери для LimeRecord \
             «Энергосбережение» в параметрах графики Windows."
        }
        Error::Windows(e) | Error::Screen(e)
            if [
                DXGI_ERROR_DEVICE_REMOVED,
                DXGI_ERROR_DEVICE_HUNG,
                DXGI_ERROR_DEVICE_RESET,
                DXGI_ERROR_DRIVER_INTERNAL_ERROR,
            ]
            .contains(&e.code()) =>
        {
            "Перезапустился драйвер видеокарты."
        }
        _ => match error.file_trouble() {
            Some(ErrorKind::StorageFull) => "На диске кончилось место. Освободи его.",
            Some(ErrorKind::PermissionDenied) => {
                "Windows не даёт записать файл в папку для клипов. Выбери другую папку или \
                 разреши LimeRecord в «Контролируемом доступе к папкам» Windows."
            }
            Some(ErrorKind::NotFound) => {
                "Папка для клипов недоступна. Подключи её диск или выбери в настройках другую."
            }
            _ => return format!("Неизвестная ошибка: {error}."),
        },
    };
    text.into()
}

/// The title and the text for a replay that the disk does not take whole.
pub fn explain_buffer(error: &Error) -> (&'static str, String) {
    match error {
        Error::NoRoom { folder, free, .. } => (
            "Откат стал короче",
            format!(
                "{} осталось {}, полный откат туда не помещается. Освободи место, и он станет \
                 длиннее.",
                disk(folder),
                size(*free, false)
            ),
        ),
        _ => (
            "Откат не пишется на диск",
            format!("Наготове только последние две минуты. Ошибка: {error}."),
        ),
    }
}

/// `7:05`, as the window shows lengths.
pub fn length(time: Duration) -> String {
    let seconds = time.as_secs();
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn disk(folder: &Path) -> String {
    match folder.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                format!("На диске {}", letter as char)
            }
            _ => "В сетевой папке".into(),
        },
        _ => "На диске".into(),
    }
}

/// In the units of Windows. What is there is rounded down and what is needed is rounded `up`, so
/// that too little never looks like enough.
fn size(bytes: u64, up: bool) -> String {
    const MEGABYTE: u64 = 1 << 20;
    const GIGABYTE: u64 = 1 << 30;
    let divide = |a: u64, b: u64| if up { a.div_ceil(b) } else { a / b };
    if bytes < GIGABYTE {
        return format!("{} МБ", divide(bytes, MEGABYTE));
    }
    let tenths = divide(bytes.saturating_mul(10), GIGABYTE);
    match (tenths / 10, tenths % 10) {
        (whole, 0) => format!("{whole} ГБ"),
        (whole, tenth) => format!("{whole},{tenth} ГБ"),
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;

    fn no_room(folder: &str, free: u64, needed: u64) -> Error {
        Error::NoRoom {
            folder: folder.into(),
            free,
            needed,
        }
    }

    #[test]
    fn too_little_room_never_looks_like_enough() {
        const GIGABYTE: u64 = 1 << 30;
        let text = |free, needed| explain(&no_room(r"D:\Клипы\Hades", free, needed));
        assert_eq!(
            text(GIGABYTE - 1, GIGABYTE),
            "На диске D свободно 1023 МБ, а нужно 1 ГБ. Освободи место."
        );
        assert_eq!(
            text(7 * GIGABYTE + GIGABYTE / 2 - 1, 7 * GIGABYTE + GIGABYTE / 2),
            "На диске D свободно 7,4 ГБ, а нужно 7,5 ГБ. Освободи место."
        );
        assert_eq!(
            explain(&no_room(r"\\server\clips", 0, 70_000_000)),
            "В сетевой папке свободно 0 МБ, а нужно 67 МБ. Освободи место."
        );
    }

    #[test]
    fn every_reason_fits_into_a_notice() {
        let kinds = [
            ErrorKind::StorageFull,
            ErrorKind::PermissionDenied,
            ErrorKind::NotFound,
        ];
        let screen = |code: windows::core::HRESULT| Error::Screen(code.into());
        let cause = || Box::new(Error::Stopped);
        let errors = kinds
            .map(|kind| Error::Io(io::Error::from(kind)))
            .into_iter()
            .chain([
                no_room(r"D:\", 1 << 40, u64::MAX),
                Error::NothingYet,
                Error::Stopped,
                Error::NoMonitor(0),
                Error::NoMonitor(2),
                Error::Encoder {
                    asked: true,
                    cause: cause(),
                },
                Error::Encoder {
                    asked: false,
                    cause: cause(),
                },
                screen(DXGI_ERROR_NOT_CURRENTLY_AVAILABLE),
                screen(DXGI_ERROR_UNSUPPORTED),
                screen(DXGI_ERROR_DEVICE_REMOVED),
            ]);
        for error in errors {
            let text = explain(&error);
            // A notice holds 255 units of UTF-16, and one more sentence may follow.
            assert!(text.encode_utf16().count() <= 200, "{text}");
            assert!(text.ends_with('.') && !text.contains("ошибка"), "{text}");
        }
        assert!(explain(&Error::Unsupported("what".into())).contains("what"));
    }
}
