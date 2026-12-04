//! Single-attachment transaction. Phoenix's host implements these traits for
//! MessagingApiV1::post_file: single requests, no redirects or ambient
//! credentials on PUT, and uncertain commit delivery classified as ambiguous.
use crate::{Envelope, attachment::LIMIT, snowflake};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    InvalidInput,
    InvalidReservation,
    Cancelled,
    ContextChanged,
    Expired,
    RateLimited,
    Failed,
    AmbiguousCommit,
}

pub struct Context {
    pub account: String,
    pub generation: u64,
    pub channel: String,
}

pub struct Operation {
    context: Context,
    envelope: Zeroizing<String>,
    envelope_digest: [u8; 32],
    ciphertext: Zeroizing<Vec<u8>>,
    ciphertext_digest: [u8; 32],
    filename: String,
    nonce: u64,
}

impl Operation {
    /// The caller supplies the encrypted blob produced by the attachment sealer.
    pub fn new(
        context: Context,
        envelope: String,
        ciphertext: Vec<u8>,
        bundle_id: [u8; 16],
        nonce: u64,
    ) -> Result<Self, Error> {
        let envelope = Zeroizing::new(envelope);
        let ciphertext = Zeroizing::new(ciphertext);
        if !snowflake(&context.account)
            || !snowflake(&context.channel)
            || envelope.len() > crate::MAX_TEXT
            || Envelope::parse(&envelope, &context.channel, &context.account).is_err()
            || !(1..=LIMIT).contains(&ciphertext.len())
        {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            context,
            envelope_digest: Sha256::digest(envelope.as_bytes()).into(),
            ciphertext_digest: Sha256::digest(&*ciphertext).into(),
            envelope,
            ciphertext,
            filename: format!("pc-{}-0.pcaf", crate::encode(bundle_id)),
            nonce,
        })
    }
    pub fn context(&self) -> &Context {
        &self.context
    }
    pub fn envelope(&self) -> &str {
        &self.envelope
    }
    pub fn envelope_digest(&self) -> &[u8; 32] {
        &self.envelope_digest
    }
    pub fn ciphertext_digest(&self) -> &[u8; 32] {
        &self.ciphertext_digest
    }
    pub fn size(&self) -> usize {
        self.ciphertext.len()
    }
    pub fn filename(&self) -> &str {
        &self.filename
    }
    pub fn nonce(&self) -> u64 {
        self.nonce
    }
}

pub struct Reservation<'a> {
    operation: &'a Operation,
    pub url: Zeroizing<String>,
    pub uploaded_filename: Zeroizing<String>,
    pub expires: u64,
}

pub trait Policy {
    /// Check current account, generation, protection, unload and cancellation, returning monotonic time.
    fn revalidate(&mut self, op: &Operation, stage: Stage) -> Result<u64, Error>;
    /// Match the exact HTTPS origin and signed URL/path for this operation.
    fn permits(&self, op: &Operation, reservation: &Reservation) -> bool;
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Reserve,
    Put,
    Commit,
}

// Private constructors and move-only permits bind authority to a particular operation and stage.
pub struct Reserve<'a>(&'a Operation);
pub struct Commit<'a>(&'a Operation, &'a str);
impl<'a> Reserve<'a> {
    pub fn bind(
        self,
        url: Zeroizing<String>,
        uploaded_filename: Zeroizing<String>,
        expires: u64,
    ) -> Reservation<'a> {
        Reservation {
            operation: self.0,
            url,
            uploaded_filename,
            expires,
        }
    }
    pub fn operation(&self) -> &Operation {
        self.0
    }
}
impl Commit<'_> {
    pub fn operation(&self) -> &Operation {
        self.0
    }
    pub fn uploaded_filename(&self) -> &str {
        self.1
    }
}

pub trait Authenticated {
    fn reserve<'a>(&mut self, permit: Reserve<'a>) -> Result<Reservation<'a>, Error>;
    /// Return AmbiguousCommit if dispatch may have succeeded.
    fn commit(&mut self, permit: Commit<'_>) -> Result<(), Error>;
}

pub struct Put<'a> {
    url: &'a str,
    bytes: &'a [u8],
}
impl Put<'_> {
    pub fn url(&self) -> &str {
        self.url
    }
    pub fn bytes(&self) -> &[u8] {
        self.bytes
    }
}
pub trait CredentialFree {
    /// Send one PUT with no credentials or redirects. A redirect is a terminal failure.
    fn put(&mut self, permit: Put<'_>) -> Result<u16, Error>;
}

/// Consume the operation. Every stage gets at most one attempt, including on rate limits.
pub fn execute(
    op: Operation,
    deadline: u64,
    policy: &mut impl Policy,
    auth: &mut impl Authenticated,
    upload: &mut impl CredentialFree,
) -> Result<(), Error> {
    let mut check = |stage, expires| {
        if policy.revalidate(&op, stage)? >= deadline.min(expires) {
            Err(Error::Expired)
        } else {
            Ok(())
        }
    };
    check(Stage::Reserve, deadline)?;
    let reservation = auth.reserve(Reserve(&op))?;
    check(Stage::Put, reservation.expires)?;
    if !std::ptr::eq(reservation.operation, &op)
        || !reservation.url.starts_with("https://")
        || reservation.url.contains(['#', '\\'])
        || reservation.url.bytes().any(|b| !b.is_ascii_graphic())
        || reservation.uploaded_filename.is_empty()
        || !policy.permits(&op, &reservation)
    {
        return Err(Error::InvalidReservation);
    }
    let status = upload.put(Put {
        url: &reservation.url,
        bytes: &op.ciphertext,
    })?;
    if !(200..300).contains(&status) {
        return Err(Error::Failed);
    }
    if policy.revalidate(&op, Stage::Commit)? >= deadline.min(reservation.expires) {
        return Err(Error::Expired);
    }
    auth.commit(Commit(&op, &reservation.uploaded_filename))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, rc::Rc};

    const URL: &str = "https://upload.example.test/slot?signature=a";
    fn input(size: usize, plain: bool) -> Result<Operation, Error> {
        let v: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/ts-vectors.json")).unwrap();
        Operation::new(
            Context {
                account: v["aliceId"].as_str().unwrap().into(),
                generation: 9,
                channel: v["channel"].as_str().unwrap().into(),
            },
            if plain {
                "hello"
            } else {
                v["messages"][2].as_str().unwrap()
            }
            .into(),
            vec![233; size],
            [4; 16],
            7,
        )
    }

    #[derive(Clone, Default)]
    struct Fake {
        mixed: bool,
        redirect: bool,
        log: Rc<RefCell<Vec<&'static str>>>,
        fail: Option<(Stage, bool)>,
        stop: Option<(Stage, bool)>,
        url: Option<&'static str>,
        expires: Option<u64>,
    }
    impl Policy for Fake {
        fn revalidate(&mut self, op: &Operation, stage: Stage) -> Result<u64, Error> {
            assert_eq!(op.context().generation, 9);
            if let Some((at, cancel)) = self.stop {
                if stage == at {
                    return Err(if cancel {
                        Error::Cancelled
                    } else {
                        Error::ContextChanged
                    });
                }
            }
            Ok(match stage {
                Stage::Reserve => 1,
                Stage::Put => 2,
                Stage::Commit => 3,
            })
        }
        fn permits(&self, _: &Operation, r: &Reservation) -> bool {
            r.url.as_str() == URL && r.uploaded_filename.as_str() == "slot/opaque"
        }
    }
    impl Authenticated for Fake {
        fn reserve<'a>(&mut self, p: Reserve<'a>) -> Result<Reservation<'a>, Error> {
            assert_eq!(p.operation().size(), 3);
            self.log.borrow_mut().push("reserve");
            if self.fail.is_some_and(|(stage, _)| stage == Stage::Reserve) {
                return Err(Error::RateLimited);
            }
            Ok(Reservation {
                operation: if self.mixed {
                    {
                        static OTHER: std::sync::OnceLock<Operation> = std::sync::OnceLock::new();
                        OTHER.get_or_init(|| input(3, false).unwrap())
                    }
                } else {
                    p.0
                },
                url: Zeroizing::new(self.url.unwrap_or(URL).into()),
                uploaded_filename: Zeroizing::new("slot/opaque".into()),
                expires: self.expires.unwrap_or(10),
            })
        }
        fn commit(&mut self, p: Commit<'_>) -> Result<(), Error> {
            self.log.borrow_mut().push("commit");
            assert_eq!(p.uploaded_filename(), "slot/opaque");
            assert_eq!(p.operation().nonce(), 7);
            match self.fail {
                Some((Stage::Commit, true)) => Err(Error::AmbiguousCommit),
                Some((Stage::Commit, false)) => Err(Error::Failed),
                _ => Ok(()),
            }
        }
    }
    impl CredentialFree for Fake {
        fn put(&mut self, p: Put<'_>) -> Result<u16, Error> {
            self.log.borrow_mut().push("put");
            assert_eq!(p.url(), URL);
            assert_eq!(p.bytes(), &[233; 3]);
            if self.fail.is_some_and(|(stage, _)| stage == Stage::Put) {
                Err(Error::Failed)
            } else {
                Ok(if self.redirect { 307 } else { 200 })
            }
        }
    }
    fn run(fake: Fake, deadline: u64, expected: Result<(), Error>, count: usize) {
        let result = execute(
            input(3, false).unwrap(),
            deadline,
            &mut fake.clone(),
            &mut fake.clone(),
            &mut fake.clone(),
        );
        assert_eq!(result, expected);
        assert_eq!(*fake.log.borrow(), ["reserve", "put", "commit"][..count]);
    }
    #[test]
    fn transcript_and_failures() {
        run(Fake::default(), 10, Ok(()), 3);
        for (stage, ambiguous, error, count) in [
            (Stage::Reserve, false, Error::RateLimited, 1),
            (Stage::Put, false, Error::Failed, 2),
            (Stage::Commit, false, Error::Failed, 3),
            (Stage::Commit, true, Error::AmbiguousCommit, 3),
        ] {
            run(
                Fake {
                    fail: Some((stage, ambiguous)),
                    ..Default::default()
                },
                10,
                Err(error),
                count,
            );
        }
    }
    #[test]
    fn invalid_urls_and_expired_permits() {
        run(
            Fake {
                mixed: true,
                ..Default::default()
            },
            10,
            Err(Error::InvalidReservation),
            1,
        );
        run(
            Fake {
                redirect: true,
                ..Default::default()
            },
            10,
            Err(Error::Failed),
            2,
        );
        for url in [
            "http://upload.example.test/slot?signature=a",
            "https://upload.example.test.evil/slot",
            "https://upload.example.test@evil/slot",
            "https://upload.example.test/slot?signature=b",
        ] {
            run(
                Fake {
                    url: Some(url),
                    ..Default::default()
                },
                10,
                Err(Error::InvalidReservation),
                1,
            );
        }
        for (deadline, count) in [(1, 0), (2, 1), (3, 2)] {
            run(Fake::default(), deadline, Err(Error::Expired), count);
        }
        for (expires, count) in [(2, 1), (3, 2)] {
            run(
                Fake {
                    expires: Some(expires),
                    ..Default::default()
                },
                10,
                Err(Error::Expired),
                count,
            );
        }
    }
    #[test]
    fn revoked_context_or_cancelled_at_each_stage() {
        for (count, stage) in [Stage::Reserve, Stage::Put, Stage::Commit]
            .into_iter()
            .enumerate()
        {
            for cancel in [true, false] {
                run(
                    Fake {
                        stop: Some((stage, cancel)),
                        ..Default::default()
                    },
                    10,
                    Err(if cancel {
                        Error::Cancelled
                    } else {
                        Error::ContextChanged
                    }),
                    count,
                );
            }
        }
    }
    #[test]
    fn input_boundaries() {
        assert!(input(1, true).is_err());
        assert!(input(0, false).is_err());
        assert!(input(1, false).is_ok());
        assert!(input(LIMIT, false).is_ok());
        assert!(input(LIMIT + 1, false).is_err());
    }
}
