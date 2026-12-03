use std::env;
use std::fs;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

fn main() {
    let args = env::args().skip(1).collect::<Vec<_>>();
    if let Some(pid_file) = args
        .iter()
        .find_map(|argument| argument.strip_prefix("--fake-pid-file="))
    {
        fs::write(pid_file, std::process::id().to_string()).expect("write fake process id");
    }
    let delay = args
        .iter()
        .find_map(|argument| argument.strip_prefix("--fake-sleep-ms="))
        .and_then(|value| value.parse::<u64>().ok());
    if args.iter().any(|argument| argument == "--flat-playlist") {
        if let Some(delay) = args
            .iter()
            .find_map(|argument| argument.strip_prefix("--fake-enumeration-sleep-ms="))
            .and_then(|value| value.parse::<u64>().ok())
        {
            thread::sleep(Duration::from_millis(delay));
        }
        if args.iter().any(|argument| argument == "--fake-empty-playlist") {
            print!("{{\"_type\":\"playlist\",\"entries\":[]}}");
        } else {
            print!(
                "{{\"_type\":\"playlist\",\"entries\":[{{\"id\":\"one\",\"title\":\"One\",\"url\":\"https://example.com/one\"}},{{\"id\":\"two\",\"title\":\"Two\",\"url\":\"https://example.com/two\"}}]}}"
            );
        }
        return;
    }

    let output_dir = args
        .windows(2)
        .find(|pair| pair[0] == "-P")
        .map(|pair| PathBuf::from(&pair[1]))
        .expect("yt-dlp output directory argument");
    fs::create_dir_all(&output_dir).expect("create staging directory");

    let url = args.last().expect("media URL");
    let name = url.rsplit('/').next().unwrap_or("video");
    if let Some(log_path) = args
        .iter()
        .find_map(|argument| argument.strip_prefix("--fake-start-log="))
    {
        use std::io::Write;
        let mut log = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)
            .expect("open fake start log");
        writeln!(log, "{name}").expect("append fake start log");
    }
    let fail_name = args
        .iter()
        .find_map(|argument| argument.strip_prefix("--fake-fail-name="));
    if fail_name.is_some_and(|expected| expected == name) {
        eprintln!("ERROR: HTTP Error 404: Not Found");
        std::process::exit(1);
    }
    let sleep_name = args
        .iter()
        .find_map(|argument| argument.strip_prefix("--fake-sleep-name="));
    if let Some(delay) = delay.filter(|_| sleep_name.is_none_or(|expected| expected == name)) {
        fs::write(output_dir.join("partial.part"), b"partial").expect("write partial file");
        thread::sleep(Duration::from_millis(delay));
    }

    let output = output_dir.join(format!("{name} [{name}].mp4"));
    fs::write(&output, format!("completed:{name}")).expect("write media file");
    println!("ALT2|50.0|1 MiB/s|1|1|video");
    println!("ALT2FILE|{}", output.display());
}
