macro_rules! halve {
    (!div $n:expr) => { reduce!(!div $n / 2) };
}

halve!(!div 8);
