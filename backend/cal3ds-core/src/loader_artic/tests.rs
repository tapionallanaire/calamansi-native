// SPDX-License-Identifier: GPL-3.0-or-later
//! A fake console that serves a title made here. No data of any game or console is in it.

use super::fake_server::{FakeServer, Reply};
use super::*;
use crate::loader::testing::{Folder, code, exheader, machine, put, put_words, smdh};
use crate::session::{OpenError, OpenRequest, RunOutcome};
use crate::system::Backend;
use cal3ds_api::host::{Host, HostEvent, InputState};
use cal3ds_api::settings::{GraphicsApi, SinkType};
use cal3ds_api::{Settings, VAddr};
use cal3ds_common::files::UserPath;
use cal3ds_fs::aes_keys::KEYS_FILE;
use cal3ds_fs::archive::{ArchiveId, ArchivePath, MediaType};
use cal3ds_fs::ecc;
use cal3ds_kernel::framework::install;
use cal3ds_net::artic::Parameter;
use sha2::{Digest, Sha256};
use std::sync::atomic::AtomicBool;

const GAME: u64 = 0x0004_0000_0F70_0000;
/// Less than a page in each request.
const MAX_SIZE: usize = 0xA80;
const PRODUCT: &[u8; 20] = b"CTR-P-TEST\0\0\0\0\0\0\x30\x31\x07\0";

struct Title {
    exheader: Vec<u8>,
    code: Vec<u8>,
    /// What to do instead for some method.
    special: fn(&Request) -> Option<Reply>,
}
impl Default for Title {
    fn default() -> Self {
        Self { exheader: exheader(GAME), code: code(), special: |_| None }
    }
}
impl Title {
    fn serve(self) -> FakeServer {
        FakeServer::start(MAX_SIZE, move |request| self.reply(request))
    }
    fn reply(&self, request: &Request) -> Reply {
        if let Some(reply) = (self.special)(request) {
            return reply;
        }
        let buffer = |data: &[u8]| Reply::Done(0, vec![data.to_vec()]);
        match &request.method[..] {
            "Process_GetTitleID" => Reply::value(GAME),
            "Process_GetExheader" => buffer(&self.exheader[..0x400]),
            "Process_GetProductInfo" => buffer(PRODUCT),
            "Process_ReadCode" => {
                let [Parameter::I32(at), Parameter::I32(len)] = request.parameters[..] else { panic!() };
                buffer(&self.code[at as usize..][..len as usize])
            }
            "Process_ReadIcon" => buffer(&smdh("Game")),
            "Process_ReadBanner" => buffer(b"banner"),
            "Process_ReadLogo" => Reply::Done(-1, Vec::new()),
            "FSUSER_OpenFileDirectly" if request.parameters[2] == Parameter::Buffer(romfs_path(0)) => {
                Reply::value(3i32)
            }
            "FSUSER_OpenFileDirectly" => Reply::Done(-1, Vec::new()),
            "FSUSER_OpenArchive" => Reply::value(9i64),
            "FSFILE_GetSize" => Reply::value(5u64),
            "FSFILE_Read" => buffer(b"romfs"),
            "System_ArticSetupVersion" => Reply::value(SETUP_TOOL_VERSION),
            _ => Reply::Done(0, Vec::new()),
        }
    }
}
fn romfs_path(part: u8) -> Vec<u8> {
    let mut path = vec![0; 20];
    (path[0], path[4], path[8]) = (2, 12, part);
    path
}
fn loader(server: &FakeServer, setup: Setup) -> ArticLoader {
    ArticLoader::new(&server.address, setup)
}
/// With the services that the loader talks to.
fn console(folder: &Folder, settings: Settings) -> Machine {
    let mut m = machine(folder, settings);
    m.start_shared_page();
    _ = install::<Cfg>(&mut m);
    _ = install::<Am>(&mut m);
    _ = install::<Apt>(&mut m);
    m
}
fn old_3ds() -> Settings {
    Settings { is_new_3ds: false, ..Settings::default() }
}

#[test]
fn a_title_of_a_console_runs() {
    let folder = Folder::new("artic");
    let server = Title::default().serve();
    let mut loader = loader(&server, Setup::None);
    assert_eq!((loader.file_type(), loader.path()), (FileType::Artic, &*loader.path.clone()));
    assert_eq!((loader.supports_save_states(), loader.is_initial_setup()), (false, false));
    // Before the start, as for the memory layout.
    assert_eq!((loader.program_id(), loader.ext_data_id()), (Ok(GAME), Ok(0x1234)));
    assert_eq!((loader.core_version(), loader.memory_mode()), (Ok(Some(0x45)), Ok(Some(MemoryMode::Dev1))));
    assert_eq!((loader.title(false).unwrap(), loader.preferred_regions()), ("Game".into(), vec![2, 5]));
    assert!(loader.code().unwrap() == code());
    assert_eq!((loader.banner().unwrap(), loader.logo()), (b"banner".to_vec(), Err(FAILED)));
    // The second half of the access descriptor comes from the capabilities.
    let raw = &loader.exheader().unwrap().raw;
    assert!(raw[..0x400] == exheader(GAME)[..0x400] && raw[0x600..] == raw[0x200..0x400]);

    let mut m = console(&folder, old_3ds());
    let process = loader.load(&mut m).unwrap();
    assert_eq!(loader.load(&mut m).err(), Some(LoadError::AlreadyLoaded));
    let methods = server.take_methods();
    let count = |method: &str| methods.iter().filter(|seen| *seen == method).count();
    for method in ["Process_GetTitleID", "Process_GetExheader", "Process_GetProductInfo", "Process_ReadIcon"] {
        assert_eq!(count(method), 1, "{method}");
    }
    // 0x4000 bytes in pieces of 0x980, twice.
    assert_eq!(count("Process_ReadCode"), 14);

    let new = m.kernel.get::<Process>(process.id()).unwrap();
    let set = m.kernel.get::<CodeSet>(new.code_set.id()).unwrap();
    assert_eq!((&*set.name, set.program_id, set.entry.0), ("Process", GAME, 0x10_0000));
    let byte = |at| new.vm.space.read::<u8>(VAddr(at));
    assert_eq!([0x10_0000, 0x10_1FFF, 0x10_2000, 0x10_3FFF, 0x10_4000].map(byte), [0xC1, 0xC2, 0x40, 0xDA, 0]);
    assert_eq!((new.ideal_processor, new.kernel_version), (1, 0x22C));
    let limit = m.kernel.get::<ResourceLimit>(new.resource_limit.as_ref().unwrap().id()).unwrap();
    assert_eq!(limit.max[LimitType::CpuTime as usize], 40);

    let id = new.id;
    m.with::<Fs, _>(|fs, _| {
        let program = fs.program(id).unwrap();
        assert_eq!((program.program_id, program.media, program.ext_data_id), (GAME, MediaType::GameCard, 0x1234));
        assert_eq!(program.path, Path::new("articbase://"));
        // Save data comes from the console now.
        server.take_requests();
        let handle = fs.archives().open(ArchiveId::SaveData, &ArchivePath::Empty, GAME).unwrap();
        fs.archives().close(handle).unwrap();
    })
    .unwrap();
    assert_eq!(server.take_methods(), ["FSUSER_OpenArchive", "FSUSER_CloseArchive"]);

    // The end of the loader closes the RomFS, although `fs` still has it.
    drop(loader);
    assert_eq!(server.take_methods(), ["FSFILE_Close"]);
    m.with::<Fs, _>(|fs, _| {
        let open = fs.archives().open(ArchiveId::SaveData, &ArchivePath::Empty, GAME);
        assert_eq!(open.err(), Some(cal3ds_api::ResultCode::UNKNOWN));
    });
}

#[test]
fn memory_of_a_new_3ds() {
    let folder = Folder::new("artic-new");
    // The same table as for an NCCH.
    for (old, new, limit) in [(0, 0, 64), (2, 0, 96), (3, 0, 80), (4, 0, 0), (9, 0, 64), (0, 1, -1), (0, 9, -1)] {
        let mut header = exheader(GAME);
        put(&mut header, 0x20C, &[3, new, 1 | old << 4]);
        let mut m = machine(&folder, Settings::default());
        let commit = |m: &Machine| {
            let limit = m.kernel.limit(LimitCategory::Application).unwrap();
            m.kernel.get::<ResourceLimit>(limit).unwrap().max[LimitType::Commit as usize]
        };
        let before = commit(&m);
        let server = Title { exheader: header, ..Title::default() }.serve();
        let mut loader = loader(&server, Setup::None);
        let caps = loader.new_3ds_capabilities().unwrap();
        assert_eq!((caps.l2_cache, caps.clock_804mhz), (true, true));
        assert_eq!(caps.memory_mode == New3dsMemoryMode::Legacy, new == 0);
        loader.load(&mut m).unwrap();
        assert_eq!(commit(&m), if limit < 0 { before } else { limit << 20 }, "{old} {new}");
    }
}

#[test]
fn ids_of_ext_save_data() {
    let of = |attributes: u8, first: u64, second: u64| {
        let mut data = exheader(GAME);
        data[0x24F] = attributes;
        put(&mut data, 0x230, &first.to_le_bytes());
        put(&mut data, 0x240, &second.to_le_bytes());
        parse_exheader(&data).unwrap().ext_data_id()
    };
    assert_eq!(of(1, 0x1_2345_6789, 7), Ok(0x1_2345_6789));
    assert_eq!(of(2, 1 << 40 | 2 << 20, 3 << 20 | 4), Ok(3));
    assert_eq!(of(2, 2 << 20 | 9, 0), Ok(2));
    assert_eq!(of(2, 0, 0), Err(LoadError::NotUsed));
}

#[test]
fn bad_answers() {
    let folder = Folder::new("artic-bad");
    let cases: [fn(&Request) -> Option<Reply>; 6] = [
        |r| (r.method == "Process_GetTitleID").then_some(Reply::Failed),
        |r| (r.method == "Process_GetExheader").then(|| Reply::Done(0, vec![vec![0; 0x800]])),
        |r| (r.method == "Process_GetProductInfo").then(|| Reply::Done(0, Vec::new())),
        |r| (r.method == "Process_ReadCode").then(|| Reply::Done(0, vec![vec![0; 0xA00]])),
        |r| (r.method == "Process_ReadCode").then(|| Reply::Done(1, vec![vec![0; 0x980]])),
        |r| (r.method == "Process_ReadCode").then_some(Reply::HangUp),
    ];
    for special in cases {
        let server = Title { special, ..Title::default() }.serve();
        let mut m = machine(&folder, old_3ds());
        assert_eq!(loader(&server, Setup::None).load(&mut m).err(), Some(FAILED));
    }
    // More memory than there is: nothing is asked for.
    let mut header = exheader(GAME);
    put_words(&mut header, 0x24, &[u32::MAX]);
    let server = Title { exheader: header, ..Title::default() }.serve();
    assert_eq!(loader(&server, Setup::None).code().err(), Some(LoadError::InvalidFormat));
    // Nobody is there, and it is asked for once.
    let mut nobody = ArticLoader::new("127.0.0.1:1", Setup::None);
    assert_eq!((nobody.program_id(), nobody.memory_mode()), (Err(FAILED), Err(FAILED)));
    assert!(nobody.news.lost.lock().is_some());
}

#[test]
fn the_setup_tool_has_a_version() {
    let server =
        Title { special: |r| (r.method == "System_ArticSetupVersion").then(|| Reply::value(3u32)), ..Title::default() };
    let server = server.serve();
    assert_eq!(loader(&server, Setup::Old3ds).program_id(), Err(FAILED));
    assert_eq!(server.take_requests(), [Request::new("System_ArticSetupVersion").i32(2)]);
    let server = Title::default().serve();
    assert_eq!(loader(&server, Setup::New3ds).program_id(), Ok(GAME));
}

/// SecureInfo of a European console, and the other files without anything in them.
fn system_file(request: &Request) -> Option<Reply> {
    if request.method != "System_GetSystemFile" {
        return None;
    }
    let [Parameter::I8(number)] = request.parameters[..] else { panic!() };
    let file = match number {
        0 => [&[0; 0x100][..], &[2, 0], b"XX0123456789012"].concat(),
        1 => [&[0; 0x108][..], &[7; 8]].concat(),
        2 => vec![0; 0x120],
        3 => vec![0; 0x100],
        4 => [&0x1122_3344_5566u64.to_le_bytes()[..], &0x7788u32.to_le_bytes()].concat(),
        _ => vec![1, 2, 3, 4, 5, 6],
    };
    Some(Reply::Done(0, vec![file]))
}

/// The keys to read a real OTP are not here, so the files that come cannot be valid.
#[test]
fn setup_takes_the_files_of_the_console() {
    let folder = Folder::new("artic-setup");
    let mut m = console(&folder, old_3ds());
    let server = Title { special: system_file, ..Title::default() }.serve();
    assert_eq!(loader(&server, Setup::Old3ds).load(&mut m).err(), Some(FAILED));
    let requests = server.take_requests();
    let files = requests.iter().filter(|request| request.method == "System_GetSystemFile").cloned();
    let expected: Vec<_> = (0..6).map(|number| Request::new("System_GetSystemFile").i8(number)).collect();
    assert_eq!(files.collect::<Vec<_>>(), expected);
    let told = requests.last().unwrap();
    assert_eq!((&*told.method, &told.parameters[0]), ("__log", &Parameter::I8(3)));

    let size = |which| std::fs::metadata(unique::path(&m.dirs, which)).unwrap().len();
    assert_eq!(UniqueFile::ALL.map(size), [0x111, 0x110, 0x100, 0x120]);
    m.with::<Cfg, _>(|cfg, _| {
        assert_eq!(cfg.config().console_id(), (0x7788, 0x1122_3344_5566));
        assert_eq!(cfg.config().mac(), [1, 2, 3, 4, 5, 6]);
    })
    .unwrap();
}

#[test]
fn setup_leaves_the_files_alone_if_one_is_missing() {
    let folder = Folder::new("artic-setup-half");
    let mut m = console(&folder, old_3ds());
    let special = |request: &Request| match request.parameters[..] {
        [Parameter::I8(5)] => Some(Reply::HangUp),
        _ => system_file(request),
    };
    let server = Title { special, ..Title::default() }.serve();
    assert_eq!(loader(&server, Setup::Old3ds).load(&mut m).err(), Some(FAILED));
    assert!(UniqueFile::ALL.iter().all(|which| !unique::path(&m.dirs, *which).exists()));
}

#[test]
fn setup_wants_a_country_of_the_region() {
    let folder = Folder::new("artic-country");
    let mut m = console(&folder, Settings { region_value: 2, ..old_3ds() });
    let server = Title::default().serve();
    let client = loader(&server, Setup::None).connect().unwrap();
    for (country, fits) in [(1, false), (64, true)] {
        m.with::<Cfg, _>(|cfg, _| {
            cfg.config().set_country(country);
            cfg.config().set_setup_needed(true);
        });
        assert_eq!(check_country(&mut m, &client).is_ok(), fits);
        assert_eq!(server.take_methods().len(), usize::from(!fits));
        assert_eq!(m.with::<Cfg, _>(|cfg, _| cfg.config().setup_needed()), Some(!fits));
    }
}

#[test]
fn setup_starts_the_nim_of_the_console() {
    let folder = Folder::new("artic-nim");
    let mut m = console(&folder, old_3ds());
    let special = |request: &Request| {
        (request.method == "System_GetNIM").then(|| {
            let mut header = exheader(NIM);
            put(&mut header, 0, b"nim\0\0\0\0\0");
            header[0x36F] = 3;
            Reply::Done(0, vec![header, code()])
        })
    };
    let server = Title { special, ..Title::default() }.serve();
    let mut loader = loader(&server, Setup::New3ds);
    let client = loader.client().unwrap();
    loader.start_nim(&mut m, &client).unwrap();
    let nim = m.kernel.memory.processes.clone().into_iter().find_map(|process| {
        let process = m.kernel.get::<Process>(process.id())?;
        let set = m.kernel.get::<CodeSet>(process.code_set.id())?;
        (set.program_id == NIM).then(|| (set.name.clone(), process.id))
    });
    let (name, id) = nim.unwrap();
    assert_eq!(name, "nim");
    assert_eq!(m.with::<Fs, _>(|fs, _| fs.program(id).unwrap().program_id), Some(NIM));
}

/// A whole console runs the title, and loses the other one.
#[test]
fn a_lost_connection_ends_the_run() {
    #[derive(Default)]
    struct Listener(Mutex<Vec<String>>);
    impl Host for Listener {
        fn input(&self) -> InputState {
            InputState::default()
        }
        fn event(&self, event: HostEvent) {
            if let HostEvent::GuestError { code: None, text } = event {
                self.0.lock().push(text);
            }
        }
    }
    static GONE: AtomicBool = AtomicBool::new(false);
    let folder = Folder::new("artic-lost");
    let mut spinner = code();
    put_words(&mut spinner, 0, &[0xEAFF_FFFE]);
    let special = |_: &Request| GONE.load(Relaxed).then_some(Reply::HangUp);
    let server = Title { code: spinner, special, ..Title::default() }.serve();
    let host = Arc::new(Listener::default());
    let request = |address: &str| OpenRequest {
        dump: format!("articbase://{address}").into(),
        game_card: None,
        user_dir: folder.0.join("user"),
        cache_dir: folder.0.join("cache"),
        bundled_mods: None,
        settings: Arc::new(Settings {
            use_cpu_jit: false,
            graphics_api: GraphicsApi::Software,
            output_type: SinkType::Null,
            frame_limit: 0.0,
            ..old_3ds()
        }),
        driver: None,
        start_state: None,
        nce_runner: None,
        room: None,
        movie: None,
    };
    let mut backend = Backend::open(request(&server.address), host.clone(), [None, None]).unwrap();
    for _ in 0..3 {
        assert_eq!(backend.run_frame(), RunOutcome::Frame, "{:?}", host.0.lock());
    }
    assert!(host.0.lock().is_empty());
    GONE.store(true, Relaxed);
    let m = backend.machine();
    m.with::<Fs, _>(|fs, _| {
        assert!(fs.archives().open(ArchiveId::SaveData, &ArchivePath::Empty, GAME).is_err());
    });
    // The thread of the client may take a moment.
    let ended = (0..1000).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(1));
        backend.run_frame() == RunOutcome::Fault
    });
    assert!(ended);
    assert_eq!(*host.0.lock(), ["The connection to the console was lost."]);
    drop(backend);

    let lost = Backend::open(request("127.0.0.1:1"), host, [None, None]);
    assert!(matches!(lost.err(), Some(OpenError::ArticDisconnected)));
}

/// The keys of the process are those that its first user finds, so this one gets a process of its own.
#[test]
fn a_whole_setup() {
    let test = "loader_artic::tests::a_whole_setup_with_keys";
    let exe = std::env::current_exe().unwrap();
    let run = std::process::Command::new(exe).args(["--exact", test, "--ignored", "--nocapture"]).output().unwrap();
    let text = String::from_utf8_lossy(&run.stdout);
    assert!(run.status.success() && text.contains("1 passed"), "{text}{}", String::from_utf8_lossy(&run.stderr));
}

/// With a made-up root key, and a console whose certificate it signed.
#[test]
#[ignore = "`a_whole_setup` runs it"]
fn a_whole_setup_with_keys() {
    let text = |text: &str| {
        let mut field = text.as_bytes().to_vec();
        field.resize(0x40, 0);
        field
    };
    const DEVICE: u32 = 0xBEEF;
    const EXPIRES: u32 = 0x6000_0000;
    let root = ecc::PrivateKey::generate();
    let private = [0x31; 0x20];
    let certificate = [
        text("Nintendo CA - G3_NintendoCTR2prod"),
        2u32.to_be_bytes().to_vec(),
        text("CT0000BEEF-00"),
        EXPIRES.to_be_bytes().to_vec(),
        ecc::PrivateKey::new(&private, true).public().to_bytes().to_vec(),
        vec![0; 0x3C],
    ]
    .concat();
    let mut otp = vec![0; 0xE0];
    put_words(&mut otp, 0, &[0xDEAD_B00F, DEVICE]);
    otp[0x18] = 5;
    put_words(&mut otp, 0x20, &[EXPIRES]);
    put(&mut otp, 0x24, &private);
    put(&mut otp, 0x44, &root.sign(&certificate).to_bytes());
    let hash = Sha256::digest(&otp);
    otp.extend(hash);

    let folder = Folder::new("artic-whole-setup");
    let hex: String = root.public().to_bytes().iter().map(|byte| format!("{byte:02X}")).collect();
    let keys = format!(":AES\notpKey={0}\notpIV={0}\n:ECC\nrootPublicXY={hex}\n", "11".repeat(16));
    let system = folder.dirs().get(UserPath::SysData);
    std::fs::create_dir_all(&system).unwrap();
    std::fs::write(system.join(KEYS_FILE), keys).unwrap();

    let serve = |otp: Vec<u8>| {
        let title = Title::default();
        FakeServer::start(MAX_SIZE, move |request| {
            let file = |data: Vec<u8>| Reply::Done(0, vec![data]);
            match (&*request.method, &request.parameters[..]) {
                ("System_GetSystemFile", [Parameter::I8(2)]) => {
                    file([b"SEED\0\0\0\0", &[0; 0x100][..], &[7; 0x18]].concat())
                }
                ("System_GetSystemFile", [Parameter::I8(3)]) => file(otp.clone()),
                ("System_GetNIM", _) => Reply::Done(0, vec![exheader(NIM), code()]),
                _ => system_file(request).unwrap_or_else(|| title.reply(request)),
            }
        })
    };
    // The second time the console is linked, so its id goes first.
    for linked in [false, true] {
        // The country fits the region of the console's files, not the one of the settings.
        let mut m = console(&folder, Settings { region_value: 1, ..old_3ds() });
        m.with::<Cfg, _>(|cfg, _| {
            cfg.config().set_country(64);
            cfg.config().set_setup_needed(true);
        });
        let server = serve(otp.clone());
        let mut loader = loader(&server, Setup::New3ds);
        assert!(loader.is_initial_setup());
        let process = loader.load(&mut m).unwrap();

        let requests = server.take_requests();
        let system: Vec<_> = requests.iter().filter(|request| request.method.starts_with("System_")).cloned().collect();
        let report = Request::new("System_ReportDeviceID").i32(DEVICE as i32);
        let files = (0..6).map(|number| Request::new("System_GetSystemFile").i8(number));
        let expected: Vec<_> = [Request::new("System_ArticSetupVersion").i32(2)]
            .into_iter()
            .chain(linked.then_some(report))
            .chain(files)
            .chain([Request::new("System_GetNIM")])
            .collect();
        assert_eq!(system, expected);

        let program = |process: &Process| m.kernel.get::<CodeSet>(process.code_set.id()).unwrap().program_id;
        let title = m.kernel.get::<Process>(process.id()).unwrap();
        assert_eq!(program(title), GAME);
        let nim = |process: &KRef| program(m.kernel.get::<Process>(process.id()).unwrap()) == NIM;
        assert_eq!(m.kernel.memory.processes.iter().filter(|process| nim(process)).count(), 1);
        assert_eq!(m.with::<Cfg, _>(|cfg, _| cfg.config().setup_needed()), Some(false));
        let arg = m.with::<Apt, _>(|apt, _| apt.manager().take_deliver_arg()).unwrap().unwrap();
        assert_eq!((arg.param, arg.hmac, arg.source_program_id), (vec![0x7A], Vec::new(), u64::MAX));
        // The title is not one of the console's, so nothing else is asked there.
        server.take_requests();
        m.with::<Fs, _>(|fs, _| _ = fs.archives().open(ArchiveId::SaveData, &ArchivePath::Empty, GAME));
        assert!(server.take_requests().is_empty());
    }
}
