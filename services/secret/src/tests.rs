// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use super::*;
pub fn checkpoint(){}
#[tokio::test]
async fn pbkdf2_600000(){
let start=std::time::Instant::now();
let _key=crypto::derive(zeroize::Zeroizing::new(b"synthetic".to_vec()),[1;32],600_000).await.unwrap();
println!("PBKDF2 600000 {:?}",start.elapsed());
}
