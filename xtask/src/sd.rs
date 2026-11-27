//! Security descriptor and corpus construction.
//!
//! Everything here builds real `SECURITY_DESCRIPTOR_RELATIVE` bytes: a header, an owner, a
//! group and a DACL of ACEs. Sizes therefore come out of the format itself rather than out of
//! a guess, which is the whole point — the xattr ceiling is measured in these bytes.

/// `SE_DACL_PRESENT | SE_SELF_RELATIVE`: a 16-bit control field, not 32.
const SD_CONTROL: [u8; 2] = [0x04, 0x80];

/// S-1-<authority>-<subauth...> with a revision of 1.
///
/// The identifier authority is six bytes, big-endian. Passing it as a `[u8; 6]` rather than a
/// slice is deliberate: a slice lets a caller hand in five bytes and silently shift every SID
/// by one, which measures the wrong thing and does not look wrong.
pub fn sid(authority: [u8; 6], subauths: &[u32]) -> Vec<u8> {
    let mut v = vec![1u8, subauths.len() as u8];
    v.extend_from_slice(&authority);
    for s in subauths {
        v.extend_from_slice(&s.to_le_bytes());
    }
    v
}

/// A domain SID: S-1-5-21-<a>-<b>-<c>-<rid>.
pub fn domain_sid(domain: [u32; 3], rid: u32) -> Vec<u8> {
    sid(
        [0, 0, 0, 0, 0, 5],
        &[21, domain[0], domain[1], domain[2], rid],
    )
}

/// A BUILTIN alias: S-1-5-32-<rid>.
pub fn builtin(rid: u32) -> Vec<u8> {
    sid([0, 0, 0, 0, 0, 5], &[32, rid])
}

/// A well-known SID with a single sub-authority, such as S-1-1-0 or S-1-5-11.
pub fn well_known(authority: u32, sub: u32) -> Vec<u8> {
    let a = authority.to_be_bytes();
    sid([0, 0, a[0], a[1], a[2], a[3]], &[sub])
}

/// One access control entry. `flags` carries the inheritance bits: 0x01 object inherit,
/// 0x02 container inherit, 0x04 inherit-only, 0x08 no-propagate.
pub fn ace(sid: &[u8], mask: u32, flags: u8) -> Vec<u8> {
    let mut body = mask.to_le_bytes().to_vec();
    body.extend_from_slice(sid);
    let mut out = vec![0x00, flags];
    out.extend_from_slice(&((4 + body.len()) as u16).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

/// Assembles a self-relative descriptor around a DACL.
pub fn descriptor(owner: &[u8], group: &[u8], acls: &[Vec<u8>]) -> Vec<u8> {
    let mut body = Vec::new();
    for a in acls {
        body.extend_from_slice(a);
    }
    // A DACL longer than the 16-bit size field cannot be expressed at all, so this is a hard
    // ceiling of the format rather than of the caller. The field counts the ACL header too.
    let acl_size = 8 + body.len();
    assert!(
        acl_size <= 65_535,
        "DACL of {acl_size} bytes does not fit the 16-bit size field"
    );

    let mut out = vec![0x01, 0x00];
    out.extend_from_slice(&SD_CONTROL);
    out.extend_from_slice(&[0u8; 16]); // owner, group, sacl and dacl offsets
    out.extend_from_slice(owner);
    out.extend_from_slice(group);
    // ACL header: revision, sbz1, size, ACE count, sbz2 — in that order, eight bytes.
    out.extend_from_slice(&[0x02, 0x00]);
    out.extend_from_slice(&(acl_size as u16).to_le_bytes());
    out.extend_from_slice(&(acls.len() as u16).to_le_bytes());
    out.extend_from_slice(&[0x00, 0x00]);
    out.extend_from_slice(&body);
    out
}

/// Standard access masks. These are the `FILE_*` combinations Windows shows as
/// "Full control", "Modify", "Read & execute" and "Read".
pub const FULL: u32 = 0x001F_01FF;
pub const MODIFY: u32 = 0x0013_01BF;
pub const READ_EXEC: u32 = 0x0012_00A9;
pub const READ: u32 = 0x0012_0089;

pub const OI: u8 = 0x01;
pub const CI: u8 = 0x02;
pub const IO: u8 = 0x08;

/// The domain the corpus is built around. Numbers are arbitrary but stable, so a change in
/// size between runs means a change in the codec and nothing else.
pub const DOMAIN: [u32; 3] = [1_041_538_422, 176_691_946, 3_890_690_068];

/// Deterministic xorshift64*, so the corpus regenerates byte for byte.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn below(&mut self, n: u32) -> u32 {
        (self.next_u64() >> 33) as u32 % n
    }

    pub fn bytes(&mut self, n: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(n);
        while out.len() < n {
            out.extend_from_slice(&self.next_u64().to_le_bytes());
        }
        out.truncate(n);
        out
    }
}

/// A descriptor modelled on a default GPO security descriptor: SYSTEM and the two admin
/// groups hold full control, Authenticated Users read and apply, and the owner inherits.
///
/// The principals and their roles are the documented defaults; the exact mask values are the
/// standard access combinations, not a capture from a live domain.
pub fn default_gpo() -> Vec<u8> {
    let acls = vec![
        ace(&builtin(544), FULL, CI),
        ace(&domain_sid(DOMAIN, 512), FULL, CI),
        ace(&well_known(5, 18), FULL, CI),
        ace(&well_known(5, 11), READ_EXEC, CI),
    ];
    descriptor(&builtin(544), &domain_sid(DOMAIN, 512), &acls)
}

/// A descriptor with delegation: many groups, mixed masks, inheritance flags in use.
pub fn delegated(n: usize, seed: u64) -> Vec<u8> {
    let mut rng = Rng::new(seed);
    let masks = [FULL, MODIFY, READ_EXEC, READ];
    let flags = [0u8, CI, OI | CI, OI | CI | IO];
    let mut acls = Vec::with_capacity(n);
    acls.push(ace(&builtin(544), FULL, CI));
    acls.push(ace(&well_known(5, 18), FULL, CI));
    for i in 0..n.saturating_sub(2) {
        let sid = match i % 4 {
            0 => builtin(544 + rng.below(8)),
            1 => well_known(5, 11 + rng.below(4)),
            2 => domain_sid(DOMAIN, 1000 + i as u32),
            _ => domain_sid(DOMAIN, 500 + rng.below(60)),
        };
        acls.push(ace(
            &sid,
            masks[rng.below(4) as usize],
            flags[rng.below(4) as usize],
        ));
    }
    descriptor(&builtin(544), &domain_sid(DOMAIN, 512), &acls)
}

/// A descriptor whose every ACE belongs to a different domain — the case where SID prefix
/// reuse gives nothing and a compressor can only win on the header structure.
pub fn foreign_domains(n: usize, seed: u64) -> Vec<u8> {
    let mut rng = Rng::new(seed);
    let mut acls = Vec::with_capacity(n);
    for _ in 0..n {
        let d = [
            rng.next_u64() as u32,
            rng.next_u64() as u32,
            rng.next_u64() as u32,
        ];
        acls.push(ace(&domain_sid(d, 1000 + rng.below(900)), READ, 0));
    }
    descriptor(&builtin(544), &domain_sid(DOMAIN, 512), &acls)
}

/// `n` ACEs in one domain with increasing RIDs: what a large delegated GPO looks like.
pub fn single_domain(n: usize) -> Vec<u8> {
    let acls = (0..n)
        .map(|i| ace(&domain_sid(DOMAIN, 1100 + i as u32), READ, 0))
        .collect::<Vec<_>>();
    descriptor(&builtin(544), &domain_sid(DOMAIN, 512), &acls)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Sizes are the whole point of this module: a SID that is one byte too long shifts every
    // measurement, and a corpus that measures the wrong thing looks perfectly healthy.
    #[test]
    fn domain_sid_is_28_bytes() {
        assert_eq!(domain_sid(DOMAIN, 512).len(), 28);
    }

    #[test]
    fn builtin_sid_is_16_bytes() {
        assert_eq!(builtin(544).len(), 16);
    }

    #[test]
    fn everyone_sid_is_12_bytes() {
        let s = well_known(1, 0);
        assert_eq!(s.len(), 12);
        assert_eq!(s, vec![1, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0]);
    }

    #[test]
    fn ace_over_a_domain_sid_is_36_bytes() {
        assert_eq!(ace(&domain_sid(DOMAIN, 512), FULL, 0).len(), 36);
    }

    #[test]
    fn descriptor_header_is_owner_group_and_dacl() {
        let owner = builtin(544);
        let group = domain_sid(DOMAIN, 512);
        let acls = vec![
            ace(&owner, FULL, CI),
            ace(&group, FULL, CI),
            ace(&well_known(5, 18), FULL, CI),
            ace(&well_known(5, 11), READ_EXEC, CI),
        ];
        let d = descriptor(&owner, &group, &acls);

        // A SECURITY_DESCRIPTOR_RELATIVE header is 20 bytes: revision and padding, a 16-bit
        // control field, then four 32-bit offsets.
        let dacl_at = 20 + owner.len() + group.len();
        let body: usize = acls.iter().map(Vec::len).sum();
        assert_eq!(d.len(), dacl_at + 8 + body);

        // The DACL size field must describe everything that follows it, and the count field
        // must match the number of ACEs — a descriptor with a zero count is a descriptor whose
        // ACEs no parser will ever look at.
        let size_field = dacl_at + 2;
        let dacl_size = u16::from_le_bytes([d[size_field], d[size_field + 1]]) as usize;
        assert_eq!(dacl_size, d.len() - dacl_at);
        let count_field = dacl_at + 4;
        let ace_count = u16::from_le_bytes([d[count_field], d[count_field + 1]]) as usize;
        assert_eq!(ace_count, acls.len());
    }
}
