fn main() {
    let mut j = jieba_rs::Jieba::new();
    let dict = "起始球 100000 n\n离线巩固 100000 n\n";
    match j.load_dict(&mut std::io::Cursor::new(dict)) {
        Ok(()) => println!("load_dict OK"),
        Err(e) => println!("load_dict ERR: {e}"),
    }
    for hmm in [true, false] {
        println!("hmm={hmm}: cut={:?}", j.cut("起始球余弦超过阈值", hmm));
        println!("hmm={hmm}: cfs={:?}", j.cut_for_search("起始球余弦超过阈值", hmm));
    }
}
