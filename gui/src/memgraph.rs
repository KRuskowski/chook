//! The memory view's link graph: a force layout of the notes and the
//! files they are about, in a unit square, settling a few steps per
//! frame so the graph visibly finds its shape (all at once with reduced
//! motion).
//!
//! Every pair of nodes pushes apart, every edge pulls its ends together,
//! and each node is drawn towards the anchor of its group (its layer,
//! or "files" for what notes are about), so layers form clusters that
//! stay readable with a couple of hundred notes. Positions start on a
//! spiral by index, so the same graph always settles the same way.

/// A node's place and its group (an index into the anchors).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Body {
  pub x: f32,
  pub y: f32,
  vx: f32,
  vy: f32,
  pub group: usize,
}

/// The layout of one graph.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
  pub bodies: Vec<Body>,
  edges: Vec<(usize, usize)>,
  anchors: Vec<(f32, f32)>,
  /// How far nodes moved in the last step; small means settled.
  pub motion: f32,
  /// Steps taken.
  pub steps: usize,
  /// What it was made for (the view's graph revision).
  pub rev: u64,
}

/// Below this motion per node a layout counts as settled.
const SETTLED: f32 = 0.0004;
/// At most this many steps, settled or not.
const MAX_STEPS: usize = 400;

impl Layout {
  /// A layout of `groups.len()` nodes (each in a group) with `edges`.
  pub fn new(groups: &[usize], edges: &[(usize, usize)], rev: u64) -> Layout {
    let n_groups = groups.iter().copied().max().map_or(1, |g| g + 1);
    // The groups' anchors on a circle (one in the middle).
    let anchors: Vec<(f32, f32)> = (0..n_groups)
      .map(|g| {
        if n_groups == 1 {
          return (0.5, 0.5);
        }
        let a = std::f32::consts::TAU * g as f32 / n_groups as f32 - 1.2;
        (0.5 + 0.28 * a.cos(), 0.5 + 0.28 * a.sin())
      })
      .collect();
    let bodies = groups
      .iter()
      .enumerate()
      .map(|(i, &group)| {
        // A golden-angle spiral around the group's anchor.
        let r = 0.02 + 0.012 * (i as f32).sqrt();
        let a = i as f32 * 2.399_963;
        let (ax, ay) = anchors[group];
        Body {
          x: ax + r * a.cos(),
          y: ay + r * a.sin(),
          vx: 0.0,
          vy: 0.0,
          group,
        }
      })
      .collect();
    let edges = edges
      .iter()
      .copied()
      .filter(|&(a, b)| a != b && a < groups.len() && b < groups.len())
      .collect();
    Layout {
      bodies,
      edges,
      anchors,
      motion: f32::MAX,
      steps: 0,
      rev,
    }
  }

  pub fn settled(&self) -> bool {
    self.bodies.is_empty()
      || self.steps >= MAX_STEPS
      || self.motion / self.bodies.len() as f32 <= SETTLED
  }

  /// One step of the simulation; returns how far the nodes moved.
  pub fn step(&mut self) -> f32 {
    let n = self.bodies.len();
    if n == 0 {
      self.motion = 0.0;
      return 0.0;
    }
    // The ideal distance between nodes, by how many share the square.
    let k = (0.35 / n as f32).sqrt().clamp(0.02, 0.12);
    let mut force = vec![(0.0f32, 0.0f32); n];
    for i in 0..n {
      for j in i + 1..n {
        let (a, b) = (self.bodies[i], self.bodies[j]);
        let (mut dx, mut dy) = (a.x - b.x, a.y - b.y);
        let mut d2 = dx * dx + dy * dy;
        if d2 < 1e-8 {
          // Two on one spot: nudge them apart in a fixed direction.
          dx = 1e-3 * ((i % 7) as f32 - 3.0);
          dy = 1e-3 * ((j % 5) as f32 - 2.0);
          d2 = dx * dx + dy * dy + 1e-8;
        }
        let push = k * k / d2;
        force[i].0 += dx * push;
        force[i].1 += dy * push;
        force[j].0 -= dx * push;
        force[j].1 -= dy * push;
      }
    }
    for &(a, b) in &self.edges {
      let (pa, pb) = (self.bodies[a], self.bodies[b]);
      let (dx, dy) = (pb.x - pa.x, pb.y - pa.y);
      let d = (dx * dx + dy * dy).sqrt().max(1e-6);
      let pull = d / k;
      force[a].0 += dx * pull;
      force[a].1 += dy * pull;
      force[b].0 -= dx * pull;
      force[b].1 -= dy * pull;
    }
    let mut moved = 0.0;
    // Cooling: big steps first, small ones later.
    let heat = 0.04 * (1.0 - self.steps as f32 / MAX_STEPS as f32).max(0.05);
    for (i, b) in self.bodies.iter_mut().enumerate() {
      let (ax, ay) = self.anchors[b.group];
      let (fx, fy) =
        (force[i].0 + (ax - b.x) * 0.9, force[i].1 + (ay - b.y) * 0.9);
      b.vx = (b.vx + fx * 0.02) * 0.6;
      b.vy = (b.vy + fy * 0.02) * 0.6;
      let speed = (b.vx * b.vx + b.vy * b.vy).sqrt();
      if speed > heat {
        b.vx *= heat / speed;
        b.vy *= heat / speed;
      }
      // At the edge a node stops instead of pushing on.
      let (x, y) = (
        (b.x + b.vx).clamp(0.03, 0.97),
        (b.y + b.vy).clamp(0.03, 0.97),
      );
      moved += (x - b.x).abs() + (y - b.y).abs();
      if x != b.x + b.vx {
        b.vx = 0.0;
      }
      if y != b.y + b.vy {
        b.vy = 0.0;
      }
      b.x = x;
      b.y = y;
    }
    self.steps += 1;
    self.motion = moved;
    moved
  }

  /// Runs up to `steps` steps, stopping once settled. Returns whether
  /// it is still moving.
  pub fn advance(&mut self, steps: usize) -> bool {
    for _ in 0..steps {
      if self.settled() {
        return false;
      }
      self.step();
    }
    !self.settled()
  }

  /// Runs until settled.
  pub fn settle(&mut self) {
    while self.advance(50) {}
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn dist(l: &Layout, a: usize, b: usize) -> f32 {
    let (p, q) = (l.bodies[a], l.bodies[b]);
    ((p.x - q.x).powi(2) + (p.y - q.y).powi(2)).sqrt()
  }

  #[test]
  fn linked_nodes_end_closer_than_unlinked_and_groups_cluster() {
    // Two groups of four; 0-1 and 4-5 linked.
    let groups = [0, 0, 0, 0, 1, 1, 1, 1];
    let mut l = Layout::new(&groups, &[(0, 1), (4, 5), (9, 9)], 1);
    assert!(!l.settled());
    let mut trace = Vec::new();
    while l.advance(1) {
      trace.push(l.motion);
    }
    assert!(l.settled());
    assert!(
      l.steps < MAX_STEPS,
      "settles before the cap: {:?}",
      &trace[trace.len().saturating_sub(5)..]
    );
    assert!(dist(&l, 0, 1) < dist(&l, 0, 2), "linked are closer");
    // Within a group closer than across.
    assert!(dist(&l, 2, 3) < dist(&l, 2, 6));
    for b in &l.bodies {
      assert!((0.0..=1.0).contains(&b.x) && (0.0..=1.0).contains(&b.y));
    }
    // The same graph settles the same way.
    let mut again = Layout::new(&groups, &[(0, 1), (4, 5)], 1);
    again.settle();
    assert_eq!(again.bodies, l.bodies);
  }

  #[test]
  fn two_hundred_nodes_settle_spread_out() {
    let groups: Vec<usize> = (0..200).map(|i| i % 4).collect();
    let edges: Vec<(usize, usize)> = (0..150).map(|i| (i, i + 50)).collect();
    let mut l = Layout::new(&groups, &edges, 1);
    l.settle();
    // No two nodes on top of each other.
    let mut close = 0;
    for a in 0..200 {
      for b in a + 1..200 {
        if dist(&l, a, b) < 0.005 {
          close += 1;
        }
      }
    }
    assert!(close < 10, "{close} pairs overlap");
    assert!(Layout::new(&[], &[], 0).settled());
  }
}
