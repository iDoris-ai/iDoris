//! 策略层的类别：L0 规则命中与 L1 语义命中的并集，以及哪些可以脱敏外发
//! （docs/design/data-protection.md §4）。`FindingKind` 是对外契约，L1 的类别
//! 不进契约，只在这里。

use idoris_contracts::inspect::FindingKind;

/// L1（本机模型）识别的类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SemanticKind {
    Person,
    Organization,
    Address,
    Compensation,
    Discipline,
    MedicalRecord,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntityKind {
    Rule(FindingKind),
    Semantic(SemanticKind),
}

impl EntityKind {
    /// 审计用的小写名。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rule(kind) => kind.as_str(),
            Self::Semantic(SemanticKind::Person) => "person",
            Self::Semantic(SemanticKind::Organization) => "organization",
            Self::Semantic(SemanticKind::Address) => "address",
            Self::Semantic(SemanticKind::Compensation) => "compensation",
            Self::Semantic(SemanticKind::Discipline) => "discipline",
            Self::Semantic(SemanticKind::MedicalRecord) => "medical_record",
        }
    }

    /// 管理员开启脱敏后能否换成占位符外发；`false` 即「永远只拦」。
    /// 故意穷尽列举：新增类别必须在这里表态，放开前先改设计 §4。
    pub const fn is_redactable(self) -> bool {
        match self {
            Self::Rule(
                FindingKind::CnMobile | FindingKind::EmailAddress | FindingKind::CnLicensePlate,
            )
            | Self::Semantic(
                SemanticKind::Person | SemanticKind::Organization | SemanticKind::Address,
            ) => true,
            Self::Rule(
                FindingKind::CnResidentId
                | FindingKind::BankCard
                | FindingKind::CnUnifiedSocialCreditCode
                | FindingKind::CnPassport
                | FindingKind::HkIdentityCard
                | FindingKind::HkMacauTravelPermit
                | FindingKind::ApiKey
                | FindingKind::PrivateKey
                | FindingKind::HighEntropySecret
                | FindingKind::CredentialPath
                | FindingKind::InputLimitExceeded,
            )
            | Self::Semantic(
                SemanticKind::Compensation | SemanticKind::Discipline | SemanticKind::MedicalRecord,
            ) => false,
        }
    }

    /// 占位符标签：`[PERSON_1]` 里的 `PERSON`。
    pub(super) fn label(self) -> String {
        match self {
            Self::Semantic(SemanticKind::Organization) => "ORG".to_owned(),
            Self::Rule(_) | Self::Semantic(_) => self.as_str().to_ascii_uppercase(),
        }
    }
}
