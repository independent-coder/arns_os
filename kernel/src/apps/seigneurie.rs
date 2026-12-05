use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::{fb, interrupts, mouse, ramfs};

static ACTIVE: AtomicBool = AtomicBool::new(false);

const MAP_W: usize = 36;
const MAP_H: usize = 22;
const RIVER_ROWS: usize = 4; // Bottom 4 rows = Fleuve Saint-Laurent

// ============================================================================
// Pure #![no_std] Simulation Core (decoupled from framebuffer rendering)
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum City {
    VilleMarie,
    Quebec,
}

impl City {
    fn name(self) -> &'static str {
        match self {
            City::VilleMarie => "Ville-Marie (Montreal)",
            City::Quebec => "Quebec (Cap-Diamant)",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Season {
    Printemps,
    Ete,
    Automne,
    Hiver,
}

impl Season {
    fn name(self) -> &'static str {
        match self {
            Season::Printemps => "Printemps",
            Season::Ete => "Ete",
            Season::Automne => "Automne",
            Season::Hiver => "Hiver",
        }
    }

    fn next(self) -> (Self, bool) {
        match self {
            Season::Printemps => (Season::Ete, false),
            Season::Ete => (Season::Automne, false),
            Season::Automne => (Season::Hiver, false),
            Season::Hiver => (Season::Printemps, true),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Tile {
    River = 0,
    Grass = 1,
    Forest = 2,
    Manor = 3,
    House = 4,
    Field = 5,
    LumberCamp = 6,
    Mill = 7,
    TradingPost = 8,
    Dock = 9,
    Chapel = 10,
}

impl Tile {
    fn label(self) -> &'static str {
        match self {
            Tile::River => "Fleuve Saint-Laurent",
            Tile::Grass => "Terre defrichee (Censive)",
            Tile::Forest => "Foret d'erables et pins",
            Tile::Manor => "Manoir Seigneurial",
            Tile::House => "Maison de Censitaire",
            Tile::Field => "Champ de ble",
            Tile::LumberCamp => "Cabane de bucherons",
            Tile::Mill => "Moulin banal",
            Tile::TradingPost => "Comptoir des fourrures",
            Tile::Dock => "Quai / Port",
            Tile::Chapel => "Chapelle paroissiale",
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            0 => Tile::River,
            1 => Tile::Grass,
            2 => Tile::Forest,
            3 => Tile::Manor,
            4 => Tile::House,
            5 => Tile::Field,
            6 => Tile::LumberCamp,
            7 => Tile::Mill,
            8 => Tile::TradingPost,
            9 => Tile::Dock,
            10 => Tile::Chapel,
            _ => Tile::Grass,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BuildTool {
    Inspect,
    House,
    Field,
    LumberCamp,
    Mill,
    TradingPost,
    Dock,
    Chapel,
    ClearForest,
}

impl BuildTool {
    fn label(self) -> &'static str {
        match self {
            BuildTool::Inspect => "Inspecter",
            BuildTool::House => "Maison (40L 15B)",
            BuildTool::Field => "Champ (20L 5B)",
            BuildTool::LumberCamp => "Bucheron (35L 10B)",
            BuildTool::Mill => "Moulin (90L 30B)",
            BuildTool::TradingPost => "Fourrures (80L 25B)",
            BuildTool::Dock => "Quai (70L 25B)",
            BuildTool::Chapel => "Chapelle (110L 35B)",
            BuildTool::ClearForest => "Defricher (10L)",
        }
    }

    fn cost(self) -> (i32, i32) {
        // (livres, wood)
        match self {
            BuildTool::Inspect => (0, 0),
            BuildTool::House => (40, 15),
            BuildTool::Field => (20, 5),
            BuildTool::LumberCamp => (35, 10),
            BuildTool::Mill => (90, 30),
            BuildTool::TradingPost => (80, 25),
            BuildTool::Dock => (70, 25),
            BuildTool::Chapel => (110, 35),
            BuildTool::ClearForest => (10, 0),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Job {
    Colon,
    Fermier,
    Bucheron,
    Meunier,
    Coureur,
    Pecheur,
}

impl Job {
    fn name(self) -> &'static str {
        match self {
            Job::Colon => "Colon",
            Job::Fermier => "Censitaire (Fermier)",
            Job::Bucheron => "Bucheron",
            Job::Meunier => "Meunier banal",
            Job::Coureur => "Coureur des bois",
            Job::Pecheur => "Pecheur du Fleuve",
        }
    }

    fn color(self) -> (u8, u8, u8) {
        match self {
            Job::Colon => (235, 235, 240),
            Job::Fermier => (240, 200, 80),
            Job::Bucheron => (210, 110, 65),
            Job::Meunier => (245, 245, 255),
            Job::Coureur => (195, 130, 245),
            Job::Pecheur => (95, 205, 255),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Activity {
    Travail,
    Marche,
    AchatMarche,
    Messe,
    Repos,
    Chauffage,
}

impl Activity {
    fn label(self) -> &'static str {
        match self {
            Activity::Travail => "Travaille",
            Activity::Marche => "Se deplace",
            Activity::AchatMarche => "Achete au marche",
            Activity::Messe => "A la chapelle",
            Activity::Repos => "Se repose",
            Activity::Chauffage => "Se chauffe au feu",
        }
    }
}

struct Npc {
    id: u16,
    name: String,
    age: u8,
    job: Job,
    // Sub-tile fixed-point position (1 tile = 16 units)
    fx: i32,
    fy: i32,
    home: (usize, usize),
    work: Option<(usize, usize)>,
    target: (usize, usize),
    livres: i32,
    hunger: i32, // 0..100 (100 = full)
    warmth: i32, // 0..100 (100 = warm)
    energy: i32, // 0..100
    morale: i32, // 0..100
    activity: Activity,
    work_prog: u16,
}

struct Economy {
    livres: i32,
    wood: i32,
    wheat: i32,
    bread: i32,
    fish: i32,
    furs: i32,
    // Dynamic market prices (in Livres tournois)
    price_wood: i32,
    price_bread: i32,
    price_fish: i32,
    price_fur: i32,
    // Seigneurial tax rate: 0=Bas(5L), 1=Moyen(10L), 2=Eleve(18L)
    tax_level: u8,
}

impl Economy {
    fn tax_amount(&self) -> i32 {
        match self.tax_level {
            0 => 5,
            1 => 10,
            _ => 18,
        }
    }

    fn tax_label(&self) -> &'static str {
        match self.tax_level {
            0 => "Bas (5L)",
            1 => "Moyen (10L)",
            _ => "Eleve (18L)",
        }
    }

    fn update_prices(&mut self, season: Season, city: City, pop: usize) {
        let p = pop.max(1) as i32;
        let winter_bonus = if season == Season::Hiver { 4 } else { 0 };
        self.price_wood = (4 + winter_bonus + (p * 3 - self.wood) / 15).clamp(2, 18);
        self.price_bread = (5 + (p * 4 - self.bread) / 12).clamp(3, 20);
        self.price_fish = (4 + (p * 3 - self.fish) / 12).clamp(2, 16);
        let fur_city_bonus = if city == City::VilleMarie { 6 } else { 2 };
        let ship_bonus = if matches!(season, Season::Printemps | Season::Ete) { 5 } else { 0 };
        self.price_fur = (18 + fur_city_bonus + ship_bonus - self.furs / 10).clamp(12, 42);
    }
}

struct World {
    city: City,
    year: u16,
    season: Season,
    day: u8,        // 1..=30 per season
    day_ticks: u16, // 0..60 ticks per day
    map: [Tile; MAP_W * MAP_H],
    manor_pos: (usize, usize),
    npcs: Vec<Npc>,
    next_npc_id: u16,
    econ: Economy,
    ship_present: bool,
    ship_x: i32, // visual animation along river
    rng: u64,
    logs: Vec<String>,
    anim_tick: u32,
}

const FIRST_NAMES: &[&str] = &[
    "Jean-Baptiste", "Etienne", "Francois", "Louis", "Pierre", "Joseph", "Guillaume", "Antoine",
    "Marie-Claire", "Marguerite", "Catherine", "Jeanne", "Madeleine", "Anne", "Genevieve", "Louise",
];
const LAST_NAMES: &[&str] = &[
    "Tremblay", "Gagnon", "Roy", "Bouchard", "Cote", "Gauthier", "Morin", "Lavoie",
    "Fortin", "Ouellet", "Pelletier", "Belanger", "Levesque", "Bergeron", "Leblanc", "Paquette",
];

fn next_rng(rng: &mut u64) -> u64 {
    *rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    *rng >> 16
}

impl World {
    fn new(city: City, seed: u64) -> Self {
        let mut rng = seed ^ 0x1665_CAFE_BEEF_1234;
        let mut map = [Tile::Grass; MAP_W * MAP_H];

        for y in 0..MAP_H {
            for x in 0..MAP_W {
                let idx = y * MAP_W + x;
                if y >= MAP_H - RIVER_ROWS {
                    map[idx] = Tile::River;
                } else if y < 6 {
                    // Dense Laurentian forest in the north
                    map[idx] = if (next_rng(&mut rng) % 10) < 8 {
                        Tile::Forest
                    } else {
                        Tile::Grass
                    };
                } else if y < 11 {
                    // Mixed woodland
                    map[idx] = if (next_rng(&mut rng) % 10) < 4 {
                        Tile::Forest
                    } else {
                        Tile::Grass
                    };
                } else {
                    // Cleared seigneurial rangs along the St. Lawrence
                    map[idx] = Tile::Grass;
                }
            }
        }

        // Starting Seigneurial estate
        let manor_pos = (MAP_W / 2, MAP_H - RIVER_ROWS - 3);
        map[manor_pos.1 * MAP_W + manor_pos.0] = Tile::Manor;
        // Starting Dock on shoreline
        map[(MAP_H - RIVER_ROWS - 1) * MAP_W + manor_pos.0] = Tile::Dock;
        // 3 starter houses & 2 starter fields + 1 lumber camp
        map[(manor_pos.1) * MAP_W + (manor_pos.0 - 4)] = Tile::House;
        map[(manor_pos.1) * MAP_W + (manor_pos.0 - 2)] = Tile::House;
        map[(manor_pos.1) * MAP_W + (manor_pos.0 + 3)] = Tile::House;
        map[(manor_pos.1 - 2) * MAP_W + (manor_pos.0 - 4)] = Tile::Field;
        map[(manor_pos.1 - 2) * MAP_W + (manor_pos.0 - 2)] = Tile::Field;
        map[7 * MAP_W + (manor_pos.0 + 4)] = Tile::LumberCamp;

        let (start_livres, start_furs) = match city {
            City::VilleMarie => (220, 6),
            City::Quebec => (260, 2),
        };

        let mut world = Self {
            city,
            year: 1665,
            season: Season::Printemps,
            day: 1,
            day_ticks: 0,
            map,
            manor_pos,
            npcs: Vec::new(),
            next_npc_id: 1,
            econ: Economy {
                livres: start_livres,
                wood: 65,
                wheat: 30,
                bread: 45,
                fish: 20,
                furs: start_furs,
                price_wood: 5,
                price_bread: 6,
                price_fish: 5,
                price_fur: 24,
                tax_level: 1,
            },
            ship_present: true,
            ship_x: 120,
            rng,
            logs: Vec::new(),
            anim_tick: 0,
        };

        world.push_log(format!(
            "Printemps 1665 : Fondation de votre seigneurie a {} !",
            city.name()
        ));
        world.push_log(String::from(
            "Conseil: Construisez un Moulin banal et un Comptoir de fourrures.",
        ));

        // Spawn 6 founding censitaires
        let homes = [
            (manor_pos.0 - 4, manor_pos.1),
            (manor_pos.0 - 2, manor_pos.1),
            (manor_pos.0 + 3, manor_pos.1),
        ];
        for i in 0..6 {
            world.spawn_npc(homes[i % homes.len()]);
        }
        world.reassign_jobs();
        world.econ.update_prices(world.season, world.city, world.npcs.len());
        world
    }

    fn push_log(&mut self, msg: String) {
        self.logs.push(msg);
        if self.logs.len() > 6 {
            self.logs.remove(0);
        }
    }

    fn spawn_npc(&mut self, home: (usize, usize)) {
        let f_idx = (next_rng(&mut self.rng) as usize) % FIRST_NAMES.len();
        let l_idx = (next_rng(&mut self.rng) as usize) % LAST_NAMES.len();
        let age = 19 + (next_rng(&mut self.rng) % 24) as u8;
        let id = self.next_npc_id;
        self.next_npc_id += 1;
        self.npcs.push(Npc {
            id,
            name: format!("{} {}", FIRST_NAMES[f_idx], LAST_NAMES[l_idx]),
            age,
            job: Job::Colon,
            fx: (home.0 as i32) * 16 + 8,
            fy: (home.1 as i32) * 16 + 8,
            home,
            work: None,
            target: home,
            livres: 24 + (next_rng(&mut self.rng) % 20) as i32,
            hunger: 80 + (next_rng(&mut self.rng) % 20) as i32,
            warmth: 85,
            energy: 90,
            morale: 78,
            activity: Activity::Repos,
            work_prog: 0,
        });
    }

    fn count_tile(&self, t: Tile) -> usize {
        self.map.iter().filter(|&&c| c == t).count()
    }

    fn housing_capacity(&self) -> usize {
        self.count_tile(Tile::House) * 2 + 2 // Manor hosts 2
    }

    fn avg_morale(&self) -> i32 {
        if self.npcs.is_empty() {
            return 50;
        }
        let sum: i32 = self.npcs.iter().map(|n| n.morale).sum();
        sum / self.npcs.len() as i32
    }

    fn reassign_jobs(&mut self) {
        // Collect all workplaces (each workplace supports 1-2 workers)
        let mut slots: Vec<((usize, usize), Job)> = Vec::new();
        for y in 0..MAP_H {
            for x in 0..MAP_W {
                match self.map[y * MAP_W + x] {
                    Tile::Field => slots.push(((x, y), Job::Fermier)),
                    Tile::LumberCamp => {
                        slots.push(((x, y), Job::Bucheron));
                        slots.push(((x, y), Job::Bucheron));
                    }
                    Tile::Mill => slots.push(((x, y), Job::Meunier)),
                    Tile::TradingPost => {
                        slots.push(((x, y), Job::Coureur));
                        slots.push(((x, y), Job::Coureur));
                    }
                    Tile::Dock => slots.push(((x, y), Job::Pecheur)),
                    _ => {}
                }
            }
        }
        // Assign NPCs deterministically
        for (idx, npc) in self.npcs.iter_mut().enumerate() {
            if let Some(&(pos, job)) = slots.get(idx) {
                npc.work = Some(pos);
                npc.job = job;
            } else {
                npc.work = None;
                npc.job = Job::Colon;
            }
        }
    }

    fn find_tile(&self, kind: Tile) -> Option<(usize, usize)> {
        for y in 0..MAP_H {
            for x in 0..MAP_W {
                if self.map[y * MAP_W + x] == kind {
                    return Some((x, y));
                }
            }
        }
        None
    }

    fn try_build(&mut self, tool: BuildTool, tx: usize, ty: usize) -> Option<String> {
        if tx >= MAP_W || ty >= MAP_H {
            return None;
        }
        let idx = ty * MAP_W + tx;
        let cur = self.map[idx];
        let (cost_l, cost_w) = tool.cost();

        if self.econ.livres < cost_l {
            return Some(format!("Pas assez de Livres (requis: {}L).", cost_l));
        }
        if self.econ.wood < cost_w {
            return Some(format!("Pas assez de Bois (requis: {}B).", cost_w));
        }

        match tool {
            BuildTool::Inspect => return None,
            BuildTool::ClearForest => {
                if cur != Tile::Forest {
                    return Some(String::from("Selectionnez une tuile de Foret a defricher."));
                }
                self.econ.livres -= cost_l;
                self.econ.wood += 8;
                self.map[idx] = Tile::Grass;
                return Some(String::from("Foret defrichee (+8 Bois) !"));
            }
            BuildTool::Dock => {
                if cur != Tile::Grass || ty != MAP_H - RIVER_ROWS - 1 {
                    return Some(String::from("Un Quai doit etre construit sur la rive du Fleuve."));
                }
                self.econ.livres -= cost_l;
                self.econ.wood -= cost_w;
                self.map[idx] = Tile::Dock;
                self.reassign_jobs();
                return Some(String::from("Nouveau Quai construit sur le Saint-Laurent !"));
            }
            _ => {
                if cur != Tile::Grass {
                    return Some(String::from("Construisez sur une terre defrichee (herbe)."));
                }
                let new_tile = match tool {
                    BuildTool::House => Tile::House,
                    BuildTool::Field => Tile::Field,
                    BuildTool::LumberCamp => Tile::LumberCamp,
                    BuildTool::Mill => Tile::Mill,
                    BuildTool::TradingPost => Tile::TradingPost,
                    BuildTool::Chapel => Tile::Chapel,
                    _ => Tile::Grass,
                };
                self.econ.livres -= cost_l;
                self.econ.wood -= cost_w;
                self.map[idx] = new_tile;
                self.reassign_jobs();
                return Some(format!("{} construit(e) !", new_tile.label()));
            }
        }
    }

    fn trade_with_ship(&mut self) -> String {
        if !self.ship_present || self.season == Season::Hiver {
            return String::from("Aucun navire au quai (le Fleuve est gele en hiver).");
        }
        if self.count_tile(Tile::Dock) == 0 {
            return String::from("Construisez un Quai pour commercer avec la France.");
        }
        let mut earned = 0i32;
        let mut sold_furs = 0i32;
        if self.econ.furs > 0 {
            sold_furs = self.econ.furs;
            earned += sold_furs * self.econ.price_fur;
            self.econ.furs = 0;
        }
        let mut sold_bread = 0i32;
        if self.econ.bread > (self.npcs.len() as i32 * 4 + 20) {
            sold_bread = self.econ.bread - (self.npcs.len() as i32 * 4 + 20);
            earned += sold_bread * self.econ.price_bread;
            self.econ.bread -= sold_bread;
        }
        if earned > 0 {
            self.econ.livres += earned;
            let msg = format!(
                "Navire du Roy: vendu {} fourrures + {} pains pour +{}L !",
                sold_furs, sold_bread, earned
            );
            self.push_log(msg.clone());
            msg
        } else if self.econ.bread < 15 && self.econ.livres >= 50 {
            // Emergency import from France
            self.econ.livres -= 50;
            self.econ.bread += 15;
            let msg = String::from("Importation d'urgence de France: +15 Pain (-50L).");
            self.push_log(msg.clone());
            msg
        } else {
            String::from("Aucune fourrure ni surplus de pain a exporter.")
        }
    }

    fn step_tick(&mut self) {
        self.anim_tick = self.anim_tick.wrapping_add(1);
        self.day_ticks += 1;

        // Animate Royal Ship along the river
        if self.ship_present && self.season != Season::Hiver {
            let dock_x = self.find_tile(Tile::Dock).map(|(x, _)| (x as i32) * 24).unwrap_or(300);
            if self.ship_x < dock_x {
                self.ship_x += 1;
            } else if self.ship_x > dock_x {
                self.ship_x -= 1;
            }
        }

        // Move & simulate every NPC smoothly
        let manor = self.manor_pos;
        let chapel = self.find_tile(Tile::Chapel);
        let is_winter = self.season == Season::Hiver;
        let is_sunday = self.day % 7 == 0;
        let has_mill = self.count_tile(Tile::Mill) > 0;

        for i in 0..self.npcs.len() {
            // 1. Choose target & activity
            let (tx, ty, act) = {
                let n = &self.npcs[i];
                if n.hunger < 42 || (is_winter && n.warmth < 42) {
                    (manor.0, manor.1, Activity::AchatMarche)
                } else if is_sunday && chapel.is_some() && self.day_ticks < 35 {
                    let c = chapel.unwrap();
                    (c.0, c.1, Activity::Messe)
                } else if n.energy < 22 || self.day_ticks >= 48 {
                    (n.home.0, n.home.1, if is_winter { Activity::Chauffage } else { Activity::Repos })
                } else if let Some(w) = n.work {
                    if n.job == Job::Fermier && is_winter {
                        (n.home.0, n.home.1, Activity::Chauffage)
                    } else {
                        (w.0, w.1, Activity::Travail)
                    }
                } else {
                    (manor.0, manor.1, Activity::Repos)
                }
            };

            let dst_fx = (tx as i32) * 16 + 8;
            let dst_fy = (ty as i32) * 16 + 8;
            let n = &mut self.npcs[i];
            n.target = (tx, ty);

            let dx = dst_fx - n.fx;
            let dy = dst_fy - n.fy;
            let arrived = dx.abs() <= 2 && dy.abs() <= 2;

            if !arrived {
                n.fx += dx.signum() * 2;
                n.fy += dy.signum() * 2;
                n.activity = Activity::Marche;
            } else {
                n.activity = act;
                match act {
                    Activity::AchatMarche => {
                        // Buy food with own Livres
                        if n.hunger < 65 {
                            if self.econ.bread > 0 && n.livres >= self.econ.price_bread {
                                self.econ.bread -= 1;
                                n.livres -= self.econ.price_bread;
                                self.econ.livres += self.econ.price_bread / 2; // seigneurial market fee
                                n.hunger = (n.hunger + 48).min(100);
                                n.morale = (n.morale + 3).min(100);
                            } else if self.econ.fish > 0 && n.livres >= self.econ.price_fish {
                                self.econ.fish -= 1;
                                n.livres -= self.econ.price_fish;
                                self.econ.livres += self.econ.price_fish / 2;
                                n.hunger = (n.hunger + 40).min(100);
                            } else if self.econ.bread > 0 {
                                // Seigneur gives charity bread so colon doesn't starve
                                self.econ.bread -= 1;
                                n.hunger = (n.hunger + 35).min(100);
                            }
                        }
                        // Buy firewood in winter
                        if is_winter && n.warmth < 65 {
                            if self.econ.wood > 0 && n.livres >= self.econ.price_wood {
                                self.econ.wood -= 1;
                                n.livres -= self.econ.price_wood;
                                self.econ.livres += self.econ.price_wood / 2;
                                n.warmth = (n.warmth + 55).min(100);
                            } else if self.econ.wood > 0 {
                                self.econ.wood -= 1;
                                n.warmth = (n.warmth + 40).min(100);
                            }
                        }
                    }
                    Activity::Messe => {
                        n.morale = (n.morale + 1).min(100);
                        n.energy = (n.energy + 1).min(100);
                    }
                    Activity::Repos | Activity::Chauffage => {
                        n.energy = (n.energy + 2).min(100);
                        if !is_winter {
                            n.warmth = (n.warmth + 2).min(100);
                        }
                    }
                    Activity::Travail => {
                        n.work_prog += 1;
                        if n.work_prog >= 18 {
                            n.work_prog = 0;
                            n.energy = (n.energy - 6).max(0);
                            match n.job {
                                Job::Fermier => {
                                    let yield_amt = match self.season {
                                        Season::Automne => 4,
                                        Season::Ete => 2,
                                        Season::Printemps => 1,
                                        Season::Hiver => 0,
                                    };
                                    if yield_amt > 0 {
                                        self.econ.wheat += yield_amt;
                                        if !has_mill {
                                            self.econ.bread += 1; // hand-milled
                                        }
                                        n.livres += yield_amt * 3;
                                    }
                                }
                                Job::Bucheron => {
                                    self.econ.wood += 3;
                                    n.livres += 5;
                                }
                                Job::Meunier => {
                                    if self.econ.wheat >= 2 {
                                        self.econ.wheat -= 2;
                                        self.econ.bread += 3;
                                        n.livres += 6;
                                        self.econ.livres += 2; // Banalite du moulin!
                                    }
                                }
                                Job::Coureur => {
                                    let bonus = if self.city == City::VilleMarie { 2 } else { 1 };
                                    self.econ.furs += bonus;
                                    n.livres += 7;
                                }
                                Job::Pecheur => {
                                    if !is_winter {
                                        self.econ.fish += 2;
                                        n.livres += 5;
                                    }
                                }
                                Job::Colon => {}
                            }
                        }
                    }
                    Activity::Marche => {}
                }
            }
        }

        // Advance day every 60 ticks (~1 sec at 1x)
        if self.day_ticks >= 60 {
            self.day_ticks = 0;
            self.on_new_day();
        }
    }

    fn on_new_day(&mut self) {
        self.day += 1;
        let is_winter = self.season == Season::Hiver;
        let has_chapel = self.count_tile(Tile::Chapel) > 0;

        for n in self.npcs.iter_mut() {
            n.hunger = (n.hunger - 5).max(0);
            n.warmth = if is_winter {
                (n.warmth - 7).max(0)
            } else {
                (n.warmth + 4).min(100)
            };
            if n.hunger < 20 || (is_winter && n.warmth < 20) {
                n.morale = (n.morale - 4).max(0);
            } else if n.hunger > 60 && n.warmth > 60 {
                let bonus = if has_chapel { 2 } else { 1 };
                n.morale = (n.morale + bonus).min(100);
            }
        }

        self.econ.update_prices(self.season, self.city, self.npcs.len());

        // New Season every 30 days
        if self.day > 30 {
            self.day = 1;
            let (next_season, new_year) = self.season.next();
            self.season = next_season;
            if new_year {
                self.year += 1;
                for n in self.npcs.iter_mut() {
                    n.age = n.age.saturating_add(1);
                }
            }
            self.on_new_season();
        }
    }

    fn on_new_season(&mut self) {
        // Collect Cens & Rentes
        let tax = self.econ.tax_amount();
        let mut collected = 0i32;
        for n in self.npcs.iter_mut() {
            let pay = n.livres.min(tax);
            n.livres -= pay;
            collected += pay;
            if self.econ.tax_level == 2 {
                n.morale = (n.morale - 8).max(0);
            } else if self.econ.tax_level == 0 {
                n.morale = (n.morale + 5).min(100);
            }
        }
        self.econ.livres += collected;

        match self.season {
            Season::Printemps => {
                self.ship_present = self.count_tile(Tile::Dock) > 0;
                self.ship_x = 0;
                self.push_log(format!(
                    "Printemps {}: Degel du Saint-Laurent ! Cens percus: +{}L.",
                    self.year, collected
                ));
                // New colonists / Filles du Roy arrive if housing & morale are good
                if self.npcs.len() < self.housing_capacity() && self.avg_morale() >= 55 {
                    let houses: Vec<(usize, usize)> = (0..MAP_H)
                        .flat_map(|y| (0..MAP_W).map(move |x| (x, y)))
                        .filter(|&(x, y)| self.map[y * MAP_W + x] == Tile::House)
                        .collect();
                    if let Some(&h) = houses.first() {
                        let to_add = (self.housing_capacity() - self.npcs.len()).min(2);
                        for k in 0..to_add {
                            let home = houses[k % houses.len()];
                            self.spawn_npc(home);
                        }
                        self.reassign_jobs();
                        self.push_log(format!(
                            "Le Navire du Roy amene {} nouveaux colons / Filles du Roy !",
                            to_add
                        ));
                        let _ = h;
                    }
                }
            }
            Season::Ete => {
                self.ship_present = self.count_tile(Tile::Dock) > 0;
                self.push_log(format!(
                    "Ete {}: Traite des fourrures active ! Cens percus: +{}L.",
                    self.year, collected
                ));
            }
            Season::Automne => {
                self.ship_present = false;
                self.push_log(format!(
                    "Automne {}: Recolte du ble ! Preparez le bois pour l'hiver (+{}L).",
                    self.year, collected
                ));
            }
            Season::Hiver => {
                self.ship_present = false;
                self.push_log(format!(
                    "Hiver {}: Le Fleuve gele ! Plus de navires (+{}L).",
                    self.year, collected
                ));
            }
        }
    }

    fn save_to_arnsfs(&self) -> bool {
        let mut s = String::new();
        s.push_str(&format!(
            "SEIGNEURIE1\n{},{},{},{},{},{},{},{},{},{},{},{}\n",
            if self.city == City::VilleMarie { 0 } else { 1 },
            self.year,
            self.season as u8,
            self.day,
            self.econ.livres,
            self.econ.wood,
            self.econ.wheat,
            self.econ.bread,
            self.econ.fish,
            self.econ.furs,
            self.econ.tax_level,
            self.npcs.len()
        ));
        for t in &self.map {
            s.push((b'0' + (*t as u8)) as char);
        }
        s.push('\n');
        ramfs::write("seigneurie.sav", s.as_bytes());
        true
    }

    fn load_from_arnsfs() -> Option<Self> {
        let data = ramfs::read("seigneurie.sav")?;
        let text = core::str::from_utf8(&data).ok()?;
        let mut lines = text.lines();
        if lines.next()? != "SEIGNEURIE1" {
            return None;
        }
        let header: Vec<i32> = lines
            .next()?
            .split(',')
            .filter_map(|p| p.parse::<i32>().ok())
            .collect();
        if header.len() < 12 {
            return None;
        }
        let map_line = lines.next()?;
        if map_line.len() < MAP_W * MAP_H {
            return None;
        }
        let city = if header[0] == 0 { City::VilleMarie } else { City::Quebec };
        let mut w = World::new(city, interrupts::ticks() ^ 0x55AA);
        w.year = header[1] as u16;
        w.season = match header[2] {
            0 => Season::Printemps,
            1 => Season::Ete,
            2 => Season::Automne,
            _ => Season::Hiver,
        };
        w.day = (header[3] as u8).clamp(1, 30);
        w.econ.livres = header[4];
        w.econ.wood = header[5];
        w.econ.wheat = header[6];
        w.econ.bread = header[7];
        w.econ.fish = header[8];
        w.econ.furs = header[9];
        w.econ.tax_level = (header[10] as u8).min(2);
        let pop_target = (header[11] as usize).clamp(1, 64);

        for (i, b) in map_line.bytes().take(MAP_W * MAP_H).enumerate() {
            w.map[i] = Tile::from_u8(b.saturating_sub(b'0'));
            if w.map[i] == Tile::Manor {
                w.manor_pos = (i % MAP_W, i / MAP_W);
            }
        }
        w.npcs.clear();
        let houses: Vec<(usize, usize)> = (0..MAP_H)
            .flat_map(|y| (0..MAP_W).map(move |x| (x, y)))
            .filter(|&(x, y)| w.map[y * MAP_W + x] == Tile::House)
            .collect();
        for i in 0..pop_target {
            let home = houses.get(i % houses.len().max(1)).copied().unwrap_or(w.manor_pos);
            w.spawn_npc(home);
        }
        w.reassign_jobs();
        w.econ.update_prices(w.season, w.city, w.npcs.len());
        w.push_log(String::from("Partie chargee depuis seigneurie.sav !"));
        Some(w)
    }
}

// ============================================================================
// UI State & HD Renderer
// ============================================================================

enum Selection {
    None,
    Tile(usize, usize),
    Npc(u16),
}

struct GameState {
    in_menu: bool,
    has_save: bool,
    world: World,
    tool: BuildTool,
    selection: Selection,
    paused: bool,
    speed: usize, // 1, 2, 4
    prev_left: bool,
    prev_right: bool,
    toast: String,
    toast_until: u64,
    dirty: bool,
}

static STATE: Mutex<Option<GameState>> = Mutex::new(None);

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start() {
    let seed = interrupts::ticks().wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let has_save = ramfs::read("seigneurie.sav").is_some();
    *STATE.lock() = Some(GameState {
        in_menu: true,
        has_save,
        world: World::new(City::VilleMarie, seed),
        tool: BuildTool::Inspect,
        selection: Selection::None,
        paused: false,
        speed: 1,
        prev_left: false,
        prev_right: false,
        toast: String::new(),
        toast_until: 0,
        dirty: true,
    });
    ACTIVE.store(true, Ordering::Relaxed);
    render();
}

fn set_toast(st: &mut GameState, msg: String) {
    st.toast = msg;
    st.toast_until = interrupts::ticks() + interrupts::TIMER_HZ * 3;
    st.dirty = true;
}

pub fn handle_key(key: DecodedKey) {
    let mut guard = STATE.lock();
    let Some(st) = guard.as_mut() else {
        return;
    };

    if st.in_menu {
        match key {
            DecodedKey::RawKey(KeyCode::Escape) | DecodedKey::Unicode('\x1b' | 'q' | 'Q') => {
                ACTIVE.store(false, Ordering::Relaxed);
                *guard = None;
            }
            DecodedKey::Unicode('1') | DecodedKey::Unicode('\n') | DecodedKey::Unicode('\r') => {
                st.world = World::new(City::VilleMarie, interrupts::ticks() ^ 0x1665);
                st.in_menu = false;
                st.dirty = true;
            }
            DecodedKey::Unicode('2') => {
                st.world = World::new(City::Quebec, interrupts::ticks() ^ 0x1608);
                st.in_menu = false;
                st.dirty = true;
            }
            DecodedKey::Unicode('c' | 'C' | '3') if st.has_save => {
                if let Some(w) = World::load_from_arnsfs() {
                    st.world = w;
                    st.in_menu = false;
                    st.dirty = true;
                }
            }
            _ => {}
        }
        return;
    }

    match key {
        DecodedKey::Unicode('q' | 'Q') => {
            ACTIVE.store(false, Ordering::Relaxed);
            *guard = None;
        }
        DecodedKey::RawKey(KeyCode::Escape) | DecodedKey::Unicode('\x1b') => {
            if st.tool != BuildTool::Inspect {
                st.tool = BuildTool::Inspect;
                st.dirty = true;
            } else {
                ACTIVE.store(false, Ordering::Relaxed);
                *guard = None;
            }
        }
        DecodedKey::Unicode(' ') => {
            st.paused = !st.paused;
            st.dirty = true;
        }
        DecodedKey::Unicode('+' | '=') => {
            st.speed = match st.speed {
                1 => 2,
                2 => 4,
                _ => 4,
            };
            st.dirty = true;
        }
        DecodedKey::Unicode('-' | '_') => {
            st.speed = match st.speed {
                4 => 2,
                2 => 1,
                _ => 1,
            };
            st.dirty = true;
        }
        DecodedKey::Unicode('0') => { st.tool = BuildTool::Inspect; st.dirty = true; }
        DecodedKey::Unicode('1') => { st.tool = BuildTool::House; st.dirty = true; }
        DecodedKey::Unicode('2') => { st.tool = BuildTool::Field; st.dirty = true; }
        DecodedKey::Unicode('3') => { st.tool = BuildTool::LumberCamp; st.dirty = true; }
        DecodedKey::Unicode('4') => { st.tool = BuildTool::Mill; st.dirty = true; }
        DecodedKey::Unicode('5') => { st.tool = BuildTool::TradingPost; st.dirty = true; }
        DecodedKey::Unicode('6') => { st.tool = BuildTool::Dock; st.dirty = true; }
        DecodedKey::Unicode('7') => { st.tool = BuildTool::Chapel; st.dirty = true; }
        DecodedKey::Unicode('8') => { st.tool = BuildTool::ClearForest; st.dirty = true; }
        DecodedKey::Unicode('t' | 'T') => {
            let msg = st.world.trade_with_ship();
            set_toast(st, msg);
        }
        DecodedKey::Unicode('f' | 'F') => {
            st.world.econ.tax_level = (st.world.econ.tax_level + 1) % 3;
            let lbl = st.world.econ.tax_label();
            set_toast(st, format!("Cens & Rentes regle sur : {}", lbl));
        }
        DecodedKey::Unicode('s' | 'S') => {
            st.world.save_to_arnsfs();
            set_toast(st, String::from("Seigneurie sauvegardee dans seigneurie.sav !"));
        }
        _ => {}
    }
}

pub fn update() {
    if !is_active() {
        return;
    }

    let (mx_i, my_i, mbtn) = mouse::state_hd();
    let mx = mx_i.max(0) as usize;
    let my = my_i.max(0) as usize;
    let mleft = (mbtn & 1) != 0;
    let mright = (mbtn & 2) != 0;
    let (fb_w, fb_h) = fb::dimensions();

    {
        let mut guard = STATE.lock();
        let Some(st) = guard.as_mut() else {
            return;
        };

        if !st.in_menu {
            if !st.paused {
                for _ in 0..st.speed {
                    st.world.step_tick();
                }
            }

            let right_click = mright && !st.prev_right;
            let left_click = mleft && !st.prev_left;
            st.prev_left = mleft;
            st.prev_right = mright;

            if right_click {
                st.tool = BuildTool::Inspect;
            }

            if left_click {
                let top_h = 34usize;
                let side_w = 320usize.min(fb_w / 3);
                let map_area_w = fb_w.saturating_sub(side_w);
                let bot_h = 96usize;
                let map_area_h = fb_h.saturating_sub(top_h + bot_h);
                let tile_px = (map_area_w / MAP_W).min(map_area_h / MAP_H).max(12);
                let map_ox = (map_area_w.saturating_sub(tile_px * MAP_W)) / 2;
                let map_oy = top_h + (map_area_h.saturating_sub(tile_px * MAP_H)) / 2;

                if mx >= map_ox && mx < map_ox + tile_px * MAP_W && my >= map_oy && my < map_oy + tile_px * MAP_H {
                    let tx = (mx - map_ox) / tile_px;
                    let ty = (my - map_oy) / tile_px;
                    if st.tool == BuildTool::Inspect {
                        // Check if user clicked near an NPC first
                        let mut found_npc = None;
                        for n in &st.world.npcs {
                            let nx = map_ox + ((n.fx as usize * tile_px) / 16);
                            let ny = map_oy + ((n.fy as usize * tile_px) / 16);
                            if nx.abs_diff(mx) <= 10 && ny.abs_diff(my) <= 10 {
                                found_npc = Some(n.id);
                                break;
                            }
                        }
                        if let Some(id) = found_npc {
                            st.selection = Selection::Npc(id);
                        } else {
                            st.selection = Selection::Tile(tx, ty);
                        }
                    } else if let Some(msg) = st.world.try_build(st.tool, tx, ty) {
                        set_toast(st, msg);
                    }
                } else if my >= fb_h.saturating_sub(bot_h) && my < fb_h.saturating_sub(bot_h - 32) {
                    // Clicked bottom toolbar buttons!
                    let tools = [
                        BuildTool::Inspect,
                        BuildTool::House,
                        BuildTool::Field,
                        BuildTool::LumberCamp,
                        BuildTool::Mill,
                        BuildTool::TradingPost,
                        BuildTool::Dock,
                        BuildTool::Chapel,
                        BuildTool::ClearForest,
                    ];
                    let btn_w = (fb_w.saturating_sub(16)) / tools.len();
                    let idx = (mx.saturating_sub(8)) / btn_w.max(1);
                    if let Some(&t) = tools.get(idx) {
                        st.tool = t;
                    }
                }
            }
        }
    }

    render();
}

fn draw_cursor(f: &mut fb::Framebuffer, mx: usize, my: usize) {
    let shape: [&str; 11] = [
        "X..........",
        "XX.........",
        "X#X........",
        "X##X.......",
        "X###X......",
        "X####X.....",
        "X#####X....",
        "X###XXXX...",
        "X#XX.......",
        "XX.........",
        "X..........",
    ];
    for (dy, row) in shape.iter().enumerate() {
        for (dx, ch) in row.bytes().enumerate() {
            if ch == b'X' {
                f.put_pixel(mx + dx, my + dy, 15, 18, 28);
            } else if ch == b'#' {
                f.put_pixel(mx + dx, my + dy, 255, 255, 255);
            }
        }
    }
}

fn draw_tile(
    f: &mut fb::Framebuffer,
    px: usize,
    py: usize,
    s: usize,
    tile: Tile,
    season: Season,
    anim: u32,
    tx: usize,
    ty: usize,
) {
    let winter = season == Season::Hiver;
    let autumn = season == Season::Automne;

    // Ground base
    match tile {
        Tile::River => {
            if winter {
                let ice_var = (((tx * 7 + ty * 13) % 3) as u8) * 6;
                f.fill_rect(px, py, s, s, 185 + ice_var, 212 + ice_var, 238);
                if (tx + ty) % 5 == 0 {
                    f.fill_rect(px + 2, py + s / 2, s.saturating_sub(4), 1, 225, 240, 255);
                }
            } else {
                let wave = ((anim / 10 + tx as u32 + ty as u32) % 4) as u8;
                f.fill_rect(px, py, s, s, 24, 82 + wave * 4, 152 + wave * 5);
                let wx = ((anim as usize / 3 + tx * 5) % s.saturating_sub(4).max(1)) + 1;
                f.fill_rect(px + wx, py + s / 2, 4.min(s), 1, 110, 175, 235);
            }
            return;
        }
        _ => {
            let (gr, gg, gb): (u8, u8, u8) = if winter {
                (218, 228, 238)
            } else if autumn {
                (118, 128, 66)
            } else if season == Season::Ete {
                (66, 134, 62)
            } else {
                (78, 148, 74)
            };
            let checker: u8 = if (tx + ty) % 2 == 0 { 0 } else { 5 };
            f.fill_rect(px, py, s, s, gr.saturating_sub(checker), gg.saturating_sub(checker), gb.saturating_sub(checker));
        }
    }

    // Structures & vegetation
    let m = (s / 8).max(2);
    match tile {
        Tile::Forest => {
            // Trunk
            f.fill_rect(px + s / 2 - 2, py + s - m - 5, 4, 6, 92, 58, 34);
            // Foliage (maple red/orange in autumn, snow-dusted pine in winter!)
            let (cr, cg, cb) = if winter {
                (48, 92, 72)
            } else if autumn {
                if (tx + ty) % 2 == 0 { (212, 92, 34) } else { (228, 158, 38) }
            } else {
                (28, 96, 44)
            };
            f.fill_rect(px + m, py + m + 2, s - m * 2, s / 2, cr, cg, cb);
            f.fill_rect(px + m + 2, py + m, s - m * 2 - 4, 4, if winter { 235 } else { cr }, if winter { 242 } else { cg + 16 }, if winter { 250 } else { cb });
        }
        Tile::Field => {
            let (fr, fg, fb_c) = if winter {
                (205, 215, 226)
            } else if autumn || season == Season::Ete {
                (218, 182, 62)
            } else {
                (120, 178, 72)
            };
            f.fill_rect(px + 2, py + 2, s - 4, s - 4, 108, 76, 46);
            let mut ry = 4;
            while ry + 2 < s - 2 {
                f.fill_rect(px + 3, py + ry, s - 6, 2, fr, fg, fb_c);
                ry += 4;
            }
        }
        Tile::Manor => {
            f.fill_rect(px + 2, py + s / 3, s - 4, s - s / 3 - 2, 222, 216, 202);
            f.fill_rect(px + 1, py + 2, s - 2, s / 3, 138, 42, 42); // Royal roof
            f.fill_rect(px + s / 2 - 2, py + s - 7, 4, 5, 82, 50, 28);
            f.fill_rect(px + 4, py + s / 2, 3, 3, 250, 220, 110);
            f.fill_rect(px + s - 7, py + s / 2, 3, 3, 250, 220, 110);
            f.draw_rect_outline(px + 1, py + 1, s - 2, s - 2, 245, 208, 86);
        }
        Tile::House => {
            f.fill_rect(px + 3, py + s / 2 - 1, s - 6, s / 2 - 1, 186, 152, 112);
            f.fill_rect(px + 2, py + 3, s - 4, s / 2 - 3, if winter { 230 } else { 126 }, if winter { 236 } else { 72 }, if winter { 244 } else { 44 });
            f.fill_rect(px + s / 2 - 1, py + s - 6, 3, 4, 72, 46, 26);
            if winter {
                // Animated chimney smoke
                let sy = ((anim / 8 + tx as u32) % 4) as usize;
                f.fill_rect(px + s - 6, py.saturating_sub(sy), 3, 3, 210, 215, 225);
            }
        }
        Tile::LumberCamp => {
            f.fill_rect(px + 2, py + s / 2, s - 4, s / 2 - 2, 132, 86, 48);
            f.fill_rect(px + 3, py + 4, s - 6, s / 2 - 4, 96, 62, 34);
            // Stacked logs
            f.fill_rect(px + 3, py + s - 5, 6, 3, 172, 118, 66);
        }
        Tile::Mill => {
            // Stone tower + rotating windmill blades
            f.fill_rect(px + s / 3, py + 4, s / 3 + 2, s - 6, 178, 178, 186);
            f.fill_rect(px + s / 3 - 1, py + 2, s / 3 + 4, 4, 128, 64, 44);
            let cx = px + s / 2;
            let cy = py + s / 3 + 2;
            if (anim / 10) % 2 == 0 {
                f.fill_rect(cx.saturating_sub(6), cy, 13, 2, 238, 228, 198);
                f.fill_rect(cx, cy.saturating_sub(6), 2, 13, 238, 228, 198);
            } else {
                for d in 0..6 {
                    f.put_pixel(cx.saturating_sub(d), cy.saturating_sub(d), 238, 228, 198);
                    f.put_pixel(cx + d, cy + d, 238, 228, 198);
                    f.put_pixel(cx + d, cy.saturating_sub(d), 238, 228, 198);
                    f.put_pixel(cx.saturating_sub(d), cy + d, 238, 228, 198);
                }
            }
        }
        Tile::TradingPost => {
            f.fill_rect(px + 2, py + 4, s - 4, s - 6, 120, 74, 42);
            f.draw_rect_outline(px + 2, py + 4, s - 4, s - 6, 195, 130, 245);
            f.fill_rect(px + s / 2 - 3, py + s / 2 - 2, 6, 5, 165, 98, 52);
        }
        Tile::Dock => {
            f.fill_rect(px + 3, py + 2, s - 6, s - 2, 146, 102, 60);
            for dy in (4..s).step_by(4) {
                f.fill_rect(px + 3, py + dy, s - 6, 1, 98, 66, 36);
            }
        }
        Tile::Chapel => {
            f.fill_rect(px + 4, py + s / 3, s - 8, s - s / 3 - 2, 232, 230, 224);
            f.fill_rect(px + s / 2 - 2, py + 2, 4, s / 3, 190, 195, 206);
            // Golden cross
            f.fill_rect(px + s / 2, py, 1, 5, 250, 215, 80);
            f.fill_rect(px + s / 2 - 2, py + 2, 5, 1, 250, 215, 80);
        }
        _ => {}
    }
}

fn render() {
    let guard = STATE.lock();
    let Some(st) = guard.as_ref() else {
        return;
    };
    let (mx_i, my_i, _) = mouse::state_hd();
    let mx = mx_i.max(0) as usize;
    let my = my_i.max(0) as usize;

    fb::with_fb(|f| {
        let fb_w = f.width();
        let fb_h = f.height();
        f.fill_rect(0, 0, fb_w, fb_h, 16, 19, 28);

        if st.in_menu {
            let cw = 580usize.min(fb_w.saturating_sub(40));
            let ch = 280usize;
            let cx = (fb_w - cw) / 2;
            let cy = (fb_h - ch) / 2;
            f.fill_rect(cx, cy, cw, ch, 22, 26, 42);
            f.draw_rect_outline(cx, cy, cw, ch, 240, 200, 90);
            f.fill_rect(cx + 1, cy + 1, cw - 2, 34, 34, 42, 70);
            f.draw_str_8x8(cx + 24, cy + 13, "LA SEIGNEURIE - Nouvelle-France (1665)", 245, 212, 102, 1);

            let intro = [
                "Gerez votre seigneurie sur le bord du Fleuve Saint-Laurent !",
                "Economie vivante (offre/demande), 4 saisons quebecoises,",
                "censitaires autonomes, moulin banal, traite des fourrures.",
                "",
                "  [1] Fonder a VILLE-MARIE (Montreal) - Bonus Fourrures",
                "  [2] Fonder a QUEBEC (Cap-Diamant)   - Bonus Commerce & Or",
            ];
            for (i, line) in intro.iter().enumerate() {
                f.draw_str_8x8(cx + 24, cy + 54 + i * 22, line, 220, 228, 248, 1);
            }
            if st.has_save {
                f.draw_str_8x8(cx + 24, cy + 196, "  [C] Charger votre partie sauvegardee (seigneurie.sav)", 158, 206, 106, 1);
            }
            f.draw_str_8x8(cx + 24, cy + 240, "  [Esc / Q] Retour au shell ArnsOS", 150, 160, 190, 1);
            draw_cursor(f, mx, my);
            f.present();
            return;
        }

        let top_h = 34usize;
        let side_w = 320usize.min(fb_w / 3);
        let bot_h = 96usize;
        let map_area_w = fb_w.saturating_sub(side_w);
        let map_area_h = fb_h.saturating_sub(top_h + bot_h);
        let tile_px = (map_area_w / MAP_W).min(map_area_h / MAP_H).max(12);
        let map_ox = (map_area_w.saturating_sub(tile_px * MAP_W)) / 2;
        let map_oy = top_h + (map_area_h.saturating_sub(tile_px * MAP_H)) / 2;

        // 1. Top Resource & Date HUD
        f.fill_rect(0, 0, fb_w, top_h, 22, 26, 42);
        f.fill_rect(0, top_h - 1, fb_w, 1, 218, 178, 86);
        let w = &st.world;
        let top_left = format!(
            "{} | {} J.{:02} ({}) | Pop:{}/{} Moral:{}%",
            w.city.name(),
            w.season.name(),
            w.day,
            w.year,
            w.npcs.len(),
            w.housing_capacity(),
            w.avg_morale()
        );
        f.draw_str_8x8(10, 13, &top_left, 245, 215, 110, 1);

        let top_res = format!(
            "Or:{}L  Bois:{}  Ble:{}  Pain:{}  Pois:{}  Four:{}  [{}x{}]",
            w.econ.livres,
            w.econ.wood,
            w.econ.wheat,
            w.econ.bread,
            w.econ.fish,
            w.econ.furs,
            st.speed,
            if st.paused { " PAUSE" } else { "" }
        );
        let rx = fb_w.saturating_sub(top_res.len() * 8 + 10);
        f.draw_str_8x8(rx, 13, &top_res, 158, 220, 255, 1);

        // 2. Render Map Tiles
        for ty in 0..MAP_H {
            for tx in 0..MAP_W {
                let px = map_ox + tx * tile_px;
                let py = map_oy + ty * tile_px;
                draw_tile(f, px, py, tile_px, w.map[ty * MAP_W + tx], w.season, w.anim_tick, tx, ty);
            }
        }

        // Royal Ship on the St. Lawrence!
        if w.ship_present && w.season != Season::Hiver {
            let sx = map_ox + (w.ship_x as usize).min((MAP_W - 2) * tile_px);
            let sy = map_oy + (MAP_H - RIVER_ROWS) * tile_px + 6;
            f.fill_rect(sx, sy + 10, 34, 10, 118, 72, 38); // Hull
            f.fill_rect(sx + 15, sy - 8, 2, 18, 92, 56, 30); // Mast
            f.fill_rect(sx + 6, sy - 6, 20, 12, 245, 245, 250); // White Royal Sail
            f.fill_rect(sx + 14, sy - 3, 4, 6, 240, 200, 70); // Fleur-de-lys hint
        }

        // 3. Render Autonomous NPCs on the map
        for n in &w.npcs {
            let nx = map_ox + ((n.fx as usize * tile_px) / 16);
            let ny = map_oy + ((n.fy as usize * tile_px) / 16);
            let (r, g, b) = n.job.color();
            // Shadow + body + head
            f.fill_rect(nx.saturating_sub(3), ny + 2, 6, 2, 15, 18, 24);
            f.fill_rect(nx.saturating_sub(2), ny.saturating_sub(2), 5, 5, r, g, b);
            f.fill_rect(nx.saturating_sub(1), ny.saturating_sub(5), 3, 3, 242, 204, 172);
            if matches!(st.selection, Selection::Npc(id) if id == n.id) {
                f.draw_rect_outline(nx.saturating_sub(5), ny.saturating_sub(7), 11, 13, 255, 235, 90);
            }
        }

        // Hover tile highlight
        if mx >= map_ox && mx < map_ox + tile_px * MAP_W && my >= map_oy && my < map_oy + tile_px * MAP_H {
            let htx = (mx - map_ox) / tile_px;
            let hty = (my - map_oy) / tile_px;
            let col = if st.tool == BuildTool::Inspect { (125, 207, 255) } else { (158, 206, 106) };
            f.draw_rect_outline(map_ox + htx * tile_px, map_oy + hty * tile_px, tile_px, tile_px, col.0, col.1, col.2);
        }

        // 4. Right Side Panel (Economy, Taxes, Inspector)
        let sx = fb_w.saturating_sub(side_w);
        f.fill_rect(sx, top_h, side_w, fb_h.saturating_sub(top_h + bot_h), 20, 24, 38);
        f.fill_rect(sx, top_h, 1, fb_h.saturating_sub(top_h + bot_h), 64, 76, 112);

        let mut cy = top_h + 10;
        f.draw_str_8x8(sx + 10, cy, "=== MARCHE & FISCALITE ===", 245, 212, 102, 1);
        cy += 18;
        let market_lines = [
            format!("Prix Bois     : {} L", w.econ.price_wood),
            format!("Prix Pain     : {} L", w.econ.price_bread),
            format!("Prix Poisson  : {} L", w.econ.price_fish),
            format!("Prix Fourrure : {} L", w.econ.price_fur),
            format!("Cens & Rentes : {} [F]", w.econ.tax_label()),
            format!(
                "Navire du Roy : {}",
                if w.ship_present && w.season != Season::Hiver { "AU QUAI [T]" } else { "Absent" }
            ),
        ];
        for line in &market_lines {
            f.draw_str_8x8(sx + 10, cy, line, 210, 220, 245, 1);
            cy += 16;
        }

        cy += 8;
        f.fill_rect(sx + 8, cy, side_w - 16, 1, 56, 66, 98);
        cy += 10;
        f.draw_str_8x8(sx + 10, cy, "=== INSPECTEUR ===", 125, 207, 255, 1);
        cy += 18;

        match st.selection {
            Selection::Npc(id) => {
                if let Some(n) = w.npcs.iter().find(|n| n.id == id) {
                    let info = [
                        format!("Nom     : {}", n.name),
                        format!("Age     : {} ans", n.age),
                        format!("Metier  : {}", n.job.name()),
                        format!("Action  : {}", n.activity.label()),
                        format!("Bourse  : {} Livres", n.livres),
                        format!("Faim    : {}%", n.hunger),
                        format!("Chaleur : {}%", n.warmth),
                        format!("Energie : {}%", n.energy),
                        format!("Moral   : {}%", n.morale),
                    ];
                    for line in &info {
                        f.draw_str_8x8(sx + 10, cy, line, 225, 232, 250, 1);
                        cy += 16;
                    }
                }
            }
            Selection::Tile(tx, ty) => {
                let t = w.map[ty * MAP_W + tx];
                f.draw_str_8x8(sx + 10, cy, t.label(), 225, 232, 250, 1);
                cy += 18;
                f.draw_str_8x8(sx + 10, cy, &format!("Position: ({}, {})", tx, ty), 170, 182, 215, 1);
            }
            Selection::None => {
                f.draw_str_8x8(sx + 10, cy, "Cliquez sur un habitant", 160, 172, 205, 1);
                cy += 16;
                f.draw_str_8x8(sx + 10, cy, "ou une tuile pour voir", 160, 172, 205, 1);
                cy += 16;
                f.draw_str_8x8(sx + 10, cy, "sa vie et ses besoins !", 160, 172, 205, 1);
            }
        }

        // Chronique de la Seigneurie
        let log_y = fb_h.saturating_sub(bot_h + 110);
        if log_y > cy + 12 {
            f.fill_rect(sx + 8, log_y, side_w - 16, 1, 56, 66, 98);
            f.draw_str_8x8(sx + 10, log_y + 8, "=== CHRONIQUE ===", 187, 154, 247, 1);
            let max_c = (side_w.saturating_sub(20)) / 8;
            for (i, msg) in w.logs.iter().rev().take(5).enumerate() {
                let trim = if msg.len() > max_c { &msg[..max_c] } else { msg.as_str() };
                f.draw_str_8x8(sx + 10, log_y + 26 + i * 15, trim, 185, 195, 225, 1);
            }
        }

        // 5. Bottom Construction Toolbar + Hotkeys
        let by = fb_h.saturating_sub(bot_h);
        f.fill_rect(0, by, fb_w, bot_h, 22, 26, 42);
        f.fill_rect(0, by, fb_w, 1, 64, 76, 112);

        let tools = [
            (BuildTool::Inspect, "0:Info"),
            (BuildTool::House, "1:Maison"),
            (BuildTool::Field, "2:Champ"),
            (BuildTool::LumberCamp, "3:Bois"),
            (BuildTool::Mill, "4:Moulin"),
            (BuildTool::TradingPost, "5:Fourr."),
            (BuildTool::Dock, "6:Quai"),
            (BuildTool::Chapel, "7:Chap."),
            (BuildTool::ClearForest, "8:Defr."),
        ];
        let btn_w = (fb_w.saturating_sub(16)) / tools.len();
        for (i, (t, short)) in tools.iter().enumerate() {
            let bx = 8 + i * btn_w;
            let active = st.tool == *t;
            f.fill_rect(
                bx + 2,
                by + 6,
                btn_w.saturating_sub(4),
                26,
                if active { 54 } else { 30 },
                if active { 76 } else { 36 },
                if active { 122 } else { 58 },
            );
            f.draw_rect_outline(
                bx + 2,
                by + 6,
                btn_w.saturating_sub(4),
                26,
                if active { 245 } else { 70 },
                if active { 212 } else { 82 },
                if active { 102 } else { 118 },
            );
            f.draw_str_8x8(bx + 8, by + 15, short, 235, 240, 255, 1);
        }

        let tool_desc = format!("Outil actif: {}  (Clic droit = annuler)", st.tool.label());
        f.draw_str_8x8(10, by + 40, &tool_desc, 158, 206, 106, 1);

        if interrupts::ticks() < st.toast_until && !st.toast.is_empty() {
            let tx = fb_w.saturating_sub(st.toast.len() * 8 + 12);
            f.draw_str_8x8(tx, by + 40, &st.toast, 255, 220, 110, 1);
        }

        let hints = "Space:Pause  +/-:Vitesse(1x-4x)  T:Commercer(Navire)  F:Cens&Rentes  S:Sauver  Q/Esc:Quitter";
        f.draw_str_8x8(10, by + 64, hints, 165, 178, 215, 1);

        draw_cursor(f, mx, my);
        f.present();
    });
}
