//! Demo data provider for testing
//!
//! Generates realistic demo data matching Python CLI behavior:
//! - 6 accounts with proper balances
//! - 180 days of transactions with realistic patterns
//! - 180 days of balance history for all accounts

use chrono::{Datelike, Duration, NaiveDate, Utc};
use rust_decimal::Decimal;

use crate::domain::{
    Account, AllocationPart, BalanceSnapshot, Holding, HoldingsSnapshot, Transaction,
};

/// Generate demo accounts
pub fn generate_demo_accounts() -> Vec<Account> {
    let now = Utc::now();

    vec![
        Account {
            id: "11111111-1111-1111-1111-111111111111".to_string(),
            name: "Primary Checking".to_string(),
            nickname: Some("Everyday Spending".to_string()),
            account_type: Some("depository".to_string()),
            classification: Some("asset".to_string()),
            currency: "USD".to_string(),
            balance: Some(Decimal::new(482347, 2)), // $4,823.47
            institution_name: Some("Chase".to_string()),
            institution_url: Some("https://chase.com".to_string()),
            institution_domain: Some("chase.com".to_string()),
            created_at: now,
            updated_at: now,
            // Demo accounts are identified by name for deduplication
            is_manual: false,
            sf_id: None,
            sf_name: None,
            sf_currency: None,
            sf_balance: None,
            sf_available_balance: None,
            sf_balance_date: None,
            sf_org_name: None,
            sf_org_url: None,
            sf_org_domain: None,
            sf_extra: None,
            lf_id: None,
            lf_name: None,
            lf_institution_name: None,
            lf_institution_logo: None,
            lf_provider: None,
            lf_currency: None,
            lf_status: None,
        },
        Account {
            id: "22222222-2222-2222-2222-222222222222".to_string(),
            name: "High-Yield Savings".to_string(),
            nickname: Some("Emergency Fund".to_string()),
            account_type: Some("depository".to_string()),
            classification: Some("asset".to_string()),
            currency: "USD".to_string(),
            balance: Some(Decimal::new(1875000, 2)), // $18,750.00
            institution_name: Some("Marcus by Goldman Sachs".to_string()),
            institution_url: Some("https://marcus.com".to_string()),
            institution_domain: Some("marcus.com".to_string()),
            created_at: now,
            updated_at: now,
            is_manual: false,
            sf_id: None,
            sf_name: None,
            sf_currency: None,
            sf_balance: None,
            sf_available_balance: None,
            sf_balance_date: None,
            sf_org_name: None,
            sf_org_url: None,
            sf_org_domain: None,
            sf_extra: None,
            lf_id: None,
            lf_name: None,
            lf_institution_name: None,
            lf_institution_logo: None,
            lf_provider: None,
            lf_currency: None,
            lf_status: None,
        },
        Account {
            id: "33333333-3333-3333-3333-333333333333".to_string(),
            name: "Sapphire Reserve".to_string(),
            nickname: Some("Travel Card".to_string()),
            account_type: Some("credit".to_string()),
            classification: Some("liability".to_string()),
            currency: "USD".to_string(),
            balance: Some(Decimal::new(-284763, 2)), // -$2,847.63
            institution_name: Some("Chase".to_string()),
            institution_url: Some("https://chase.com".to_string()),
            institution_domain: Some("chase.com".to_string()),
            created_at: now,
            updated_at: now,
            is_manual: false,
            sf_id: None,
            sf_name: None,
            sf_currency: None,
            sf_balance: None,
            sf_available_balance: None,
            sf_balance_date: None,
            sf_org_name: None,
            sf_org_url: None,
            sf_org_domain: None,
            sf_extra: None,
            lf_id: None,
            lf_name: None,
            lf_institution_name: None,
            lf_institution_logo: None,
            lf_provider: None,
            lf_currency: None,
            lf_status: None,
        },
        Account {
            id: "44444444-4444-4444-4444-444444444444".to_string(),
            name: "Citi Double Cash".to_string(),
            nickname: Some("Cashback Card".to_string()),
            account_type: Some("credit".to_string()),
            classification: Some("liability".to_string()),
            currency: "USD".to_string(),
            balance: Some(Decimal::new(-124589, 2)), // -$1,245.89
            institution_name: Some("Citi".to_string()),
            institution_url: Some("https://citi.com".to_string()),
            institution_domain: Some("citi.com".to_string()),
            created_at: now,
            updated_at: now,
            is_manual: false,
            sf_id: None,
            sf_name: None,
            sf_currency: None,
            sf_balance: None,
            sf_available_balance: None,
            sf_balance_date: None,
            sf_org_name: None,
            sf_org_url: None,
            sf_org_domain: None,
            sf_extra: None,
            lf_id: None,
            lf_name: None,
            lf_institution_name: None,
            lf_institution_logo: None,
            lf_provider: None,
            lf_currency: None,
            lf_status: None,
        },
        Account {
            id: "55555555-5555-5555-5555-555555555555".to_string(),
            name: "Individual Brokerage".to_string(),
            nickname: Some("Investments".to_string()),
            account_type: Some("investment".to_string()),
            classification: Some("asset".to_string()),
            currency: "USD".to_string(),
            balance: Some(Decimal::new(4782315, 2)), // $47,823.15
            institution_name: Some("Fidelity".to_string()),
            institution_url: Some("https://fidelity.com".to_string()),
            institution_domain: Some("fidelity.com".to_string()),
            created_at: now,
            updated_at: now,
            is_manual: false,
            sf_id: None,
            sf_name: None,
            sf_currency: None,
            sf_balance: None,
            sf_available_balance: None,
            sf_balance_date: None,
            sf_org_name: None,
            sf_org_url: None,
            sf_org_domain: None,
            sf_extra: None,
            lf_id: None,
            lf_name: None,
            lf_institution_name: None,
            lf_institution_logo: None,
            lf_provider: None,
            lf_currency: None,
            lf_status: None,
        },
        Account {
            id: "66666666-6666-6666-6666-666666666666".to_string(),
            name: "401(k)".to_string(),
            nickname: Some("Retirement".to_string()),
            account_type: Some("investment".to_string()),
            classification: Some("asset".to_string()),
            currency: "USD".to_string(),
            balance: Some(Decimal::new(8943267, 2)), // $89,432.67
            institution_name: Some("Fidelity".to_string()),
            institution_url: Some("https://fidelity.com".to_string()),
            institution_domain: Some("fidelity.com".to_string()),
            created_at: now,
            updated_at: now,
            is_manual: false,
            sf_id: None,
            sf_name: None,
            sf_currency: None,
            sf_balance: None,
            sf_available_balance: None,
            sf_balance_date: None,
            sf_org_name: None,
            sf_org_url: None,
            sf_org_domain: None,
            sf_extra: None,
            lf_id: None,
            lf_name: None,
            lf_institution_name: None,
            lf_institution_logo: None,
            lf_provider: None,
            lf_currency: None,
            lf_status: None,
        },
    ]
}

/// Nobody pays the same twice for groceries or gas. If they did, it would look like a
/// subscription. It's the same every time for the same day.
fn varied(cents: i64, day: usize) -> i64 {
    cents + cents * ((day * 7919 % 241) as i64 - 120) / 1000
}

/// Generate demo transactions (180 days of realistic data)
pub fn generate_demo_transactions() -> Vec<Transaction> {
    let now = Utc::now();
    let today = now.date_naive();
    let checking_id = "11111111-1111-1111-1111-111111111111";
    let savings_id = "22222222-2222-2222-2222-222222222222";
    let credit_chase_id = "33333333-3333-3333-3333-333333333333";
    let credit_citi_id = "44444444-4444-4444-4444-444444444444";

    let mut transactions = Vec::new();

    // Generate 180 days of transactions. What happens on a day depends only on its date:
    // a later sync adds the days since, and those have to continue the pattern.
    for days_ago in 0..180 {
        let date = today - Duration::days(days_ago);
        let day_of_month = date.day();
        let day = date.num_days_from_ce() as usize;

        // Paycheck on 1st and 15th (to checking)
        if day_of_month == 1 || day_of_month == 15 {
            transactions.push(create_transaction(
                checking_id,
                date,
                Decimal::new(425000, 2), // $4,250.00
                "ACME CORP PAYROLL DIRECT DEPOSIT",
                vec!["income".to_string(), "salary".to_string()],
                now,
            ));
        }

        // Rent on 5th (from checking)
        if day_of_month == 5 {
            transactions.push(create_transaction(
                checking_id,
                date,
                Decimal::new(-225000, 2), // -$2,250.00
                "APARTMENT RENT PAYMENT",
                vec!["rent".to_string(), "housing".to_string()],
                now,
            ));
        }

        // Utilities on 10th (from checking)
        if day_of_month == 10 {
            transactions.push(create_transaction(
                checking_id,
                date,
                Decimal::new(-15000, 2), // -$150.00
                "CITY UTILITIES - ELECTRIC",
                vec!["utilities".to_string()],
                now,
            ));
            transactions.push(create_transaction(
                checking_id,
                date,
                Decimal::new(-7500, 2), // -$75.00
                "COMCAST INTERNET",
                vec!["utilities".to_string(), "internet".to_string()],
                now,
            ));
        }

        // Savings transfer on 16th, in both accounts
        if day_of_month == 16 {
            transactions.push(create_transaction(
                checking_id,
                date,
                Decimal::new(-75000, 2), // -$750.00
                "TRANSFER TO SAVINGS",
                vec!["transfer".to_string(), "savings".to_string()],
                now,
            ));
            transactions.push(create_transaction(
                savings_id,
                date,
                Decimal::new(75000, 2), // $750.00
                "TRANSFER FROM CHECKING",
                // Without "savings": the budget has that, and both sides together are nothing.
                vec!["transfer".to_string()],
                now,
            ));
        }

        // Insurance on 20th (from checking)
        if day_of_month == 20 {
            transactions.push(create_transaction(
                checking_id,
                date,
                Decimal::new(-18500, 2), // -$185.00
                "STATE FARM AUTO INSURANCE",
                vec!["insurance".to_string(), "auto".to_string()],
                now,
            ));
        }

        // Credit card payments on 25th (Chase) and 20th (Citi), also in both accounts
        if day_of_month == 25 {
            transactions.push(create_transaction(
                checking_id,
                date,
                Decimal::new(-250000, 2), // -$2,500.00
                "CHASE CREDIT CARD PAYMENT",
                vec!["payment".to_string()],
                now,
            ));
            transactions.push(create_transaction(
                credit_chase_id,
                date,
                Decimal::new(250000, 2), // $2,500.00
                "PAYMENT RECEIVED - THANK YOU",
                vec!["payment".to_string()],
                now,
            ));
        }
        if day_of_month == 20 {
            transactions.push(create_transaction(
                checking_id,
                date,
                Decimal::new(-100000, 2), // -$1,000.00
                "CITI CREDIT CARD PAYMENT",
                vec!["payment".to_string()],
                now,
            ));
            transactions.push(create_transaction(
                credit_citi_id,
                date,
                Decimal::new(100000, 2), // $1,000.00
                "ONLINE PAYMENT, THANK YOU",
                vec!["payment".to_string()],
                now,
            ));
        }

        // Groceries every 3-4 days (on Chase card)
        if day % 3 == 0 {
            let amounts = [-8523i64, -6745, -9234, -7100, -5899, -10523];
            let amount = amounts[day / 3 % amounts.len()];
            transactions.push(create_transaction(
                credit_chase_id,
                date,
                Decimal::new(varied(amount, day), 2),
                "WHOLE FOODS MARKET",
                vec!["groceries".to_string(), "food".to_string()],
                now,
            ));
        }

        // Coffee every 2 days (on Citi card)
        if day % 2 == 0 {
            transactions.push(create_transaction(
                credit_citi_id,
                date,
                Decimal::new(-565, 2), // -$5.65
                "STARBUCKS",
                vec!["coffee".to_string(), "food".to_string()],
                now,
            ));
        }

        // Dining out twice a week (on Chase card)
        if day % 3 == 1 || day % 7 == 0 {
            let restaurants = [
                ("CHIPOTLE MEXICAN GRILL", -1250i64),
                ("SWEETGREEN", -1450),
                ("THE CAPITAL GRILLE", -8500),
                ("PHO RESTAURANTS", -2200),
                ("SHAKE SHACK", -1875),
            ];
            let (name, amount) = restaurants[day % restaurants.len()];
            transactions.push(create_transaction(
                credit_chase_id,
                date,
                Decimal::new(varied(amount, day), 2),
                name,
                vec!["dining".to_string(), "food".to_string()],
                now,
            ));
        }

        // Gas every 7 days (on Citi card)
        if day % 7 == 0 {
            transactions.push(create_transaction(
                credit_citi_id,
                date,
                Decimal::new(varied(-5500, day), 2), // about -$55
                "SHELL OIL",
                vec!["gas".to_string(), "transportation".to_string()],
                now,
            ));
        }

        // Subscriptions on various days
        if day_of_month == 3 {
            transactions.push(create_transaction(
                credit_chase_id,
                date,
                Decimal::new(-1599, 2), // -$15.99
                "NETFLIX",
                vec!["entertainment".to_string(), "subscription".to_string()],
                now,
            ));
        }
        if day_of_month == 7 {
            transactions.push(create_transaction(
                credit_chase_id,
                date,
                Decimal::new(-1099, 2), // -$10.99
                "SPOTIFY PREMIUM",
                vec!["entertainment".to_string(), "subscription".to_string()],
                now,
            ));
        }
        if day_of_month == 12 {
            transactions.push(create_transaction(
                credit_citi_id,
                date,
                Decimal::new(-999, 2), // -$9.99
                "AMAZON PRIME",
                vec!["subscription".to_string()],
                now,
            ));
        }
        if day_of_month == 15 {
            transactions.push(create_transaction(
                credit_citi_id,
                date,
                Decimal::new(-4999, 2), // -$49.99
                "GYM MEMBERSHIP",
                vec!["health".to_string(), "fitness".to_string()],
                now,
            ));
        }

        // Shopping every 10 days (on Chase card)
        if day % 10 == 0 {
            let shops = [
                ("AMAZON.COM", -3299i64),
                ("TARGET", -7850),
                ("BEST BUY", -12999),
                ("NORDSTROM", -18500),
                ("HOME DEPOT", -8725),
            ];
            let (name, amount) = shops[day / 10 % shops.len()];
            transactions.push(create_transaction(
                credit_chase_id,
                date,
                Decimal::new(varied(amount, day), 2),
                name,
                vec!["shopping".to_string()],
                now,
            ));
        }
    }

    transactions
}

fn create_transaction(
    account_id: &str,
    date: NaiveDate,
    amount: Decimal,
    description: &str,
    tags: Vec<String>,
    now: chrono::DateTime<Utc>,
) -> Transaction {
    let mut tx = Transaction::new(account_id, amount, date);
    tx.description = Some(description.to_string());
    tx.tags = tags;
    tx.created_at = now;
    tx.updated_at = now;
    // Fingerprint will be calculated by the sync service for deduplication
    tx
}

/// Simple deterministic random number generator (LCG)
/// Uses fixed seed for reproducibility
struct SimpleRng {
    state: u64,
}

impl SimpleRng {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next(&mut self) -> f64 {
        // Linear congruential generator
        self.state = self
            .state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        // Convert to 0.0-1.0 range
        (self.state >> 32) as f64 / u32::MAX as f64
    }
}

/// Generate demo balance snapshots (180 days of history for all accounts)
pub fn generate_demo_balance_snapshots() -> Vec<BalanceSnapshot> {
    let now = Utc::now();
    let today = now.date_naive();

    // Account configurations: (id, current_balance, balance_type, volatility)
    let account_configs = [
        (
            "11111111-1111-1111-1111-111111111111",
            4823.47_f64,
            "checking",
            0.02,
        ),
        (
            "22222222-2222-2222-2222-222222222222",
            18750.00,
            "savings",
            0.01,
        ),
        (
            "33333333-3333-3333-3333-333333333333",
            -2847.63,
            "credit_chase",
            0.15,
        ),
        (
            "44444444-4444-4444-4444-444444444444",
            -1245.89,
            "credit_citi",
            0.12,
        ),
        (
            "55555555-5555-5555-5555-555555555555",
            47823.15,
            "market",
            0.08,
        ),
        (
            "66666666-6666-6666-6666-666666666666",
            89432.67,
            "market",
            0.06,
        ),
    ];

    let mut snapshots = Vec::new();
    let mut rng = SimpleRng::new(42); // Fixed seed for reproducibility

    for (account_id, current_balance, balance_type, volatility) in &account_configs {
        let mut balance = *current_balance;

        // Generate 180 days of history going backward
        for day in 0..180 {
            let date = today - Duration::days(day);
            let day_of_month = date.day();

            match *balance_type {
                "market" => {
                    // Investment: about 10% a year, with ups and downs. Going backward,
                    // so each day's change is taken off again.
                    let noise = (rng.next() - 0.5) * volatility * 0.2;
                    balance /= 1.0 + 0.10 / 365.0 + noise;
                    // What's put aside from each paycheck
                    if day_of_month == 1 || day_of_month == 15 {
                        balance -= current_balance * 0.005;
                    }
                }
                "savings" => {
                    // Savings: Gradual growth with monthly deposits
                    if day_of_month == 16 {
                        balance -= 750.0; // Remove transfer going backward
                    }
                    if day_of_month == 28 {
                        // Remove monthly interest
                        let monthly_interest = balance * (0.04 / 12.0);
                        balance -= monthly_interest;
                    }
                    balance *= 1.0 + (rng.next() - 0.5) * 0.002;
                }
                "credit_chase" => {
                    // Chase credit card: paid on 25th
                    if day_of_month == 25 {
                        balance = current_balance * 0.15; // After payment
                    } else if day_of_month < 25 {
                        let progress = day_of_month as f64 / 25.0;
                        balance = current_balance * (0.15 + 0.85 * progress);
                    } else {
                        let progress = (day_of_month - 25) as f64 / 5.0;
                        balance = current_balance * (0.15 + 0.3 * progress);
                    }
                    balance *= 1.0 + (rng.next() - 0.5) * volatility;
                }
                "credit_citi" => {
                    // Citi credit card: paid on 20th
                    if day_of_month == 20 {
                        balance = current_balance * 0.10; // After payment
                    } else if day_of_month < 20 {
                        let progress = day_of_month as f64 / 20.0;
                        balance = current_balance * (0.10 + 0.90 * progress);
                    } else {
                        let progress = (day_of_month - 20) as f64 / 10.0;
                        balance = current_balance * (0.10 + 0.35 * progress);
                    }
                    balance *= 1.0 + (rng.next() - 0.5) * volatility;
                }
                "checking" => {
                    // Checking: Paycheck cycles + bill payments
                    if day_of_month == 1 || day_of_month == 15 {
                        balance = current_balance * 1.8; // After paycheck
                    } else if day_of_month == 2 || day_of_month == 16 {
                        balance = current_balance * 1.6; // Day after paycheck
                    } else if day_of_month == 5 {
                        balance = current_balance * 0.7; // After rent
                    } else {
                        let base_ratio = 0.8 + (rng.next() * 0.6);
                        balance = current_balance * base_ratio;
                    }
                }
                _ => {}
            }

            // Create snapshot at end of day
            let snapshot_time = date.and_hms_opt(23, 59, 59).unwrap();
            snapshots.push(BalanceSnapshot::new(
                *account_id,
                Decimal::new((balance * 100.0).round() as i64, 2),
                snapshot_time,
                "sync",
            ));
        }
    }

    snapshots
}

/// Generate SQL that seeds Budget plugin data: a category set for the last
/// three months (including the current one) matching the demo tag vocabulary,
/// plus one rollover into the current month. Keeps the Budget plugin populated
/// in demo mode and gives the query cookbook's budget queries rows to return.
/// Demo investment holdings: (account, as_of, snapshot). Today's snapshots
/// roughly match the demo balances; a snapshot from about a month ago shows history.
pub fn generate_demo_holdings() -> Vec<(&'static str, NaiveDate, HoldingsSnapshot)> {
    let brokerage = "55555555-5555-5555-5555-555555555555";
    let retirement = "66666666-6666-6666-6666-666666666666";
    let today = Utc::now().date_naive();
    let d = |cents: i64| Some(Decimal::new(cents, 2));
    let pos = |name: &str,
               ticker: Option<&str>,
               cusip: Option<&str>,
               qty: i64,
               price_c: i64,
               basis_c: Option<i64>| Holding {
        name: Some(name.to_string()),
        ticker: ticker.map(str::to_string),
        cusip: cusip.map(str::to_string),
        quantity: Some(Decimal::new(qty, 3)),
        price: d(price_c),
        value: Some((Decimal::new(qty, 3) * Decimal::new(price_c, 2)).round_dp(2)),
        cost_basis: basis_c.and_then(d),
        currency: Some("USD".to_string()),
        ..Default::default()
    };
    let snapshot = |account: &str, holdings: Vec<Holding>| {
        let total = holdings.iter().filter_map(|h| h.value).sum();
        HoldingsSnapshot {
            provider_account_id: account.to_string(),
            total_value: Some(total),
            currency: Some("USD".to_string()),
            holdings,
        }
    };
    let brokerage_today = vec![
        pos(
            "VANGUARD TOTAL STOCK MARKET ETF",
            Some("VTI"),
            Some("922908769"),
            120_000,
            30000,
            Some(3_120_000),
        ),
        pos(
            "APPLE INC",
            Some("AAPL"),
            Some("037833100"),
            30_000,
            25000,
            Some(540_000),
        ),
        pos(
            "FIDELITY GOVERNMENT MONEY MARKET",
            Some("SPAXX"),
            Some("31617H102"),
            4_323_150,
            100,
            None,
        ),
    ];
    let brokerage_last_month = vec![
        pos(
            "VANGUARD TOTAL STOCK MARKET ETF",
            Some("VTI"),
            Some("922908769"),
            115_000,
            29250,
            Some(2_970_000),
        ),
        pos(
            "APPLE INC",
            Some("AAPL"),
            Some("037833100"),
            30_000,
            24120,
            Some(540_000),
        ),
        pos(
            "FIDELITY GOVERNMENT MONEY MARKET",
            Some("SPAXX"),
            Some("31617H102"),
            5_811_640,
            100,
            None,
        ),
    ];
    let retirement_today = vec![pos(
        "TARGET RETIREMENT 2055 TRUST",
        None,
        None,
        575_500,
        15540,
        None,
    )];
    vec![
        (
            brokerage,
            today - Duration::days(35),
            snapshot(brokerage, brokerage_last_month),
        ),
        (brokerage, today, snapshot(brokerage, brokerage_today)),
        (retirement, today, snapshot(retirement, retirement_today)),
    ]
}

/// Demo asset-class breakdowns: (security_key, name, as_of, breakdown, source).
/// The 2055 fund has an older and a newer breakdown to show drift; Apple is
/// left unclassified on purpose.
pub fn generate_demo_allocations() -> Vec<(String, String, NaiveDate, Vec<AllocationPart>, String)>
{
    let today = Utc::now().date_naive();
    let part = |class: &str, region: Option<&str>, pct: i64| AllocationPart {
        asset_class: class.to_string(),
        region: region.map(str::to_string),
        weight: Decimal::new(pct, 2),
    };
    let fund = "name:target retirement 2055 trust".to_string();
    let fund_name = "TARGET RETIREMENT 2055 TRUST".to_string();
    vec![
        (
            "cusip:922908769".to_string(),
            "VANGUARD TOTAL STOCK MARKET ETF".to_string(),
            today - Duration::days(60),
            vec![part("stock", Some("domestic"), 100)],
            "demo".to_string(),
        ),
        (
            "cusip:31617H102".to_string(),
            "FIDELITY GOVERNMENT MONEY MARKET".to_string(),
            today - Duration::days(60),
            vec![part("cash", None, 100)],
            "demo".to_string(),
        ),
        (
            fund.clone(),
            fund_name.clone(),
            today - Duration::days(400),
            vec![
                part("stock", Some("domestic"), 56),
                part("stock", Some("international"), 37),
                part("bond", Some("domestic"), 5),
                part("bond", Some("international"), 2),
            ],
            "demo fact sheet".to_string(),
        ),
        (
            fund,
            fund_name,
            today - Duration::days(30),
            vec![
                part("stock", Some("domestic"), 54),
                part("stock", Some("international"), 36),
                part("bond", Some("domestic"), 7),
                part("bond", Some("international"), 3),
            ],
            "demo fact sheet".to_string(),
        ),
    ]
}

pub fn generate_demo_budget_sql() -> Vec<String> {
    let now = Utc::now();
    let months: Vec<String> = (0..3)
        .map(|i| {
            let mut year = now.year();
            let mut month = now.month() as i32 - i;
            if month < 1 {
                month += 12;
                year -= 1;
            }
            format!("{year:04}-{month:02}")
        })
        .collect();

    let categories: [(&str, &str, &str, &str); 10] = [
        ("income", "Income", "8500.00", "['salary']"),
        ("expense", "Rent", "2250.00", "['rent']"),
        ("expense", "Utilities", "250.00", "['utilities']"),
        ("expense", "Food", "1200.00", "['food']"),
        ("expense", "Transportation", "200.00", "['gas']"),
        ("expense", "Insurance", "185.00", "['insurance']"),
        ("expense", "Subscriptions", "50.00", "['subscription']"),
        ("expense", "Health", "60.00", "['fitness']"),
        ("expense", "Shopping", "300.00", "['shopping']"),
        ("expense", "Savings", "750.00", "['savings']"),
    ];

    let mut statements = Vec::new();
    for month in &months {
        let values: Vec<String> = categories
            .iter()
            .enumerate()
            .map(|(i, (cat_type, name, expected, tags))| {
                format!("(uuid()::VARCHAR, '{month}', '{cat_type}', '{name}', {expected}, {tags}, false, NULL, {i})")
            })
            .collect();
        statements.push(format!(
            "INSERT INTO plugin_budget.categories (category_id, month, type, name, expected, tags, require_all, amount_sign, sort_order) VALUES {}",
            values.join(", ")
        ));
    }

    statements.push(format!(
        "INSERT INTO plugin_budget.rollovers (rollover_id, source_month, from_category, to_category, to_month, amount) VALUES ('transfer-' || uuid()::VARCHAR, '{}', 'Food', 'Food', '{}', 75.00)",
        months[1], months[0]
    ));

    statements
}

// =============================================================================
// DemoDataProvider - implements DataAggregationProvider trait
// =============================================================================

use crate::domain::result::Result;
use crate::ports::{
    DataAggregationProvider, FetchAccountsResult, FetchTransactionsResult, IntegrationProvider,
};
use serde_json::Value as JsonValue;

/// Demo data provider
///
/// Implements DataAggregationProvider and IntegrationProvider traits
/// for generating realistic demo data.
pub struct DemoDataProvider;

impl DemoDataProvider {
    pub fn new() -> Self {
        Self
    }
}

impl Default for DemoDataProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl DataAggregationProvider for DemoDataProvider {
    fn name(&self) -> &str {
        "demo"
    }

    fn can_get_accounts(&self) -> bool {
        true
    }

    fn can_get_transactions(&self) -> bool {
        true
    }

    fn can_get_balances(&self) -> bool {
        true
    }

    fn get_accounts(&self, _settings: &JsonValue) -> Result<FetchAccountsResult> {
        Ok(FetchAccountsResult {
            accounts: generate_demo_accounts(),
            balance_snapshots: generate_demo_balance_snapshots(),
            warnings: Vec::new(),
            issues: Vec::new(),
            incomplete: Default::default(),
        })
    }

    fn get_transactions(
        &self,
        _start_date: NaiveDate,
        _end_date: NaiveDate,
        _account_ids: &[String],
        _settings: &JsonValue,
    ) -> Result<FetchTransactionsResult> {
        let transactions = generate_demo_transactions();

        // Convert to (provider_account_id, Transaction) pairs
        // For demo mode, we use account name as the provider ID (matched in sync service)
        let accounts = generate_demo_accounts();
        let account_id_to_name: std::collections::HashMap<String, String> =
            accounts.into_iter().map(|a| (a.id, a.name)).collect();

        let txs_with_ids: Vec<(String, Transaction)> = transactions
            .into_iter()
            .map(|tx| {
                // Use account name as provider account ID for demo mode
                let provider_account_id = account_id_to_name
                    .get(&tx.account_id)
                    .cloned()
                    .unwrap_or_else(|| tx.account_id.clone());
                (provider_account_id, tx)
            })
            .collect();

        Ok(FetchTransactionsResult {
            transactions: txs_with_ids,
            warnings: Vec::new(),
            issues: Vec::new(),
            incomplete: Default::default(),
        })
    }
}

impl IntegrationProvider for DemoDataProvider {
    fn setup(&self, _options: &JsonValue) -> Result<JsonValue> {
        // Demo integration needs no configuration
        Ok(serde_json::json!({}))
    }
}
