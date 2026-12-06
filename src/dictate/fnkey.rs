//! Automate de la touche de déclenchement (Fn) : maintien = push-to-talk, double appui = mains
//! libres.
//!
//! Chaque événement porte l'heure à laquelle la touche a bougé, prise sur l'événement clavier
//! lui-même. Un fil principal ralenti (mémoire saturée, swap) ne change donc plus la lecture des
//! appuis : un appui bref traité en retard reste un appui bref. Les minuteries (confirmation du
//! maintien, fin de l'attente du second appui) ne servent que de filet, et leurs décisions sont
//! corrigées quand un événement plus ancien arrive après elles.

use std::time::{Duration, Instant};

/// Appui plus long : maintien (push-to-talk). Plus court : premier appui d'un double appui.
pub const HOLD_CONFIRM: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Phase {
    Idle,
    /// Touche enfoncée (heure de l'appui) : capture démarrée en silence.
    Pressed(Instant),
    /// Appui bref terminé : on attend le second appui jusqu'à l'échéance.
    WaitSecond(Instant),
    /// Maintien confirmé (heure de l'appui).
    Holding(Instant),
    /// Double appui : mains libres jusqu'au prochain appui.
    HandsFree,
    /// Appui utilisé par une combinaison ou un arrêt : ignoré jusqu'au relâchement.
    Consumed,
}

/// Ce que la dictée doit faire après un événement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    /// Démarrer une capture silencieuse (maintien ou premier appui ?).
    Start,
    /// Maintien confirmé : la capture devient visible.
    ConfirmHold,
    /// Double appui : la capture en cours passe en mains libres.
    HandsFree,
    /// Double appui dont le second appui est arrivé après l'abandon de la première capture par
    /// la minuterie (il attendait dans la file) : nouvelle capture, directement en mains libres.
    StartHandsFree,
    /// Le maintien confirmé par la minuterie était un appui bref traité en retard : on attend le
    /// second appui.
    Unhold,
    /// Second appui venu après l'échéance alors que la minuterie n'avait pas encore sonné :
    /// abandon de la première capture, nouvelle prise.
    Restart,
    /// Fin de dictée : transcrire.
    Stop,
    /// Abandon silencieux de la capture.
    Cancel,
}

#[derive(Debug, Clone)]
pub struct FnKey {
    phase: Phase,
    /// Délai maximal entre le relâchement du premier appui et le second appui.
    window: Duration,
    /// Échéance d'une attente que la minuterie vient d'abandonner : un second appui daté
    /// d'avant elle reste un double appui.
    late: Option<Instant>,
}

impl FnKey {
    pub fn new(window: Duration) -> Self {
        Self { phase: Phase::Idle, window, late: None }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn window(&self) -> Duration {
        self.window
    }

    /// Retour au repos (dictée arrêtée ou annulée ailleurs : Échap, arrêt automatique…).
    pub fn reset(&mut self) {
        self.phase = Phase::Idle;
        self.late = None;
    }

    /// L'appui a servi à autre chose (arrêt, modèle pas prêt) : ignoré jusqu'au relâchement.
    pub fn consume(&mut self) {
        self.phase = Phase::Consumed;
        self.late = None;
    }

    /// Au repos ou en attente de relâchement : un appui démarrera une nouvelle prise.
    pub fn at_rest(&self) -> bool {
        matches!(self.phase, Phase::Idle | Phase::Consumed)
    }

    /// Échéance de la prochaine minuterie.
    pub fn deadline(&self) -> Option<Instant> {
        match self.phase {
            Phase::Pressed(t) => Some(t + HOLD_CONFIRM),
            Phase::WaitSecond(d) => Some(d),
            _ => None,
        }
    }

    /// Touche enfoncée à l'instant `at`.
    pub fn down(&mut self, at: Instant) -> Option<Act> {
        match self.phase {
            Phase::Idle | Phase::Consumed => {
                if self.late.take().is_some_and(|d| at <= d) {
                    self.phase = Phase::HandsFree;
                    return Some(Act::StartHandsFree);
                }
                self.phase = Phase::Pressed(at);
                Some(Act::Start)
            }
            Phase::WaitSecond(deadline) if at > deadline => {
                self.phase = Phase::Pressed(at);
                Some(Act::Restart)
            }
            Phase::WaitSecond(_) => {
                self.phase = Phase::HandsFree;
                Some(Act::HandsFree)
            }
            Phase::HandsFree => {
                self.phase = Phase::Consumed;
                Some(Act::Stop)
            }
            Phase::Pressed(_) | Phase::Holding(_) => None,
        }
    }

    /// Touche relâchée à l'instant `at`.
    pub fn up(&mut self, at: Instant) -> Option<Act> {
        match self.phase {
            Phase::Pressed(t) | Phase::Holding(t) => {
                if at.saturating_duration_since(t) < HOLD_CONFIRM {
                    let was_holding = matches!(self.phase, Phase::Holding(_));
                    self.phase = Phase::WaitSecond(at + self.window);
                    was_holding.then_some(Act::Unhold)
                } else {
                    self.phase = Phase::Idle;
                    Some(Act::Stop)
                }
            }
            Phase::Consumed => {
                self.phase = Phase::Idle;
                None
            }
            _ => None,
        }
    }

    /// Minuterie (filet) à l'instant `now`.
    pub fn timer(&mut self, now: Instant) -> Option<Act> {
        match self.phase {
            Phase::Pressed(t) if now >= t + HOLD_CONFIRM => {
                self.phase = Phase::Holding(t);
                Some(Act::ConfirmHold)
            }
            Phase::WaitSecond(deadline) if now >= deadline => {
                self.phase = Phase::Idle;
                self.late = Some(deadline);
                Some(Act::Cancel)
            }
            _ => None,
        }
    }

    /// Autre touche pendant l'appui (Fn+flèche, Fn+Suppr…) : ce n'était pas une dictée.
    pub fn combo(&mut self) -> Option<Act> {
        if matches!(self.phase, Phase::Pressed(_) | Phase::Holding(_)) {
            self.phase = Phase::Consumed;
            return Some(Act::Cancel);
        }
        None
    }

    /// Fn+Espace (mode Enregistrement) : la prise éventuelle est abandonnée.
    pub fn space(&mut self) -> Option<Act> {
        let act = matches!(self.phase, Phase::Pressed(_) | Phase::Holding(_)).then_some(Act::Cancel);
        self.phase = Phase::Consumed;
        self.late = None;
        act
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(t0: Instant, n: u64) -> Instant {
        t0 + Duration::from_millis(n)
    }

    fn key() -> (FnKey, Instant) {
        (FnKey::new(Duration::from_millis(350)), Instant::now())
    }

    #[test]
    fn hold_dictates_until_release() {
        let (mut k, t) = key();
        assert_eq!(k.down(t), Some(Act::Start));
        assert_eq!(k.timer(ms(t, 100)), None);
        assert_eq!(k.timer(ms(t, 260)), Some(Act::ConfirmHold));
        assert_eq!(k.up(ms(t, 1500)), Some(Act::Stop));
        assert_eq!(k.phase(), Phase::Idle);
    }

    #[test]
    fn double_tap_is_hands_free_until_next_press() {
        let (mut k, t) = key();
        assert_eq!(k.down(t), Some(Act::Start));
        assert_eq!(k.up(ms(t, 100)), None);
        assert_eq!(k.deadline(), Some(ms(t, 450)));
        assert_eq!(k.down(ms(t, 300)), Some(Act::HandsFree));
        assert_eq!(k.up(ms(t, 400)), None);
        assert_eq!(k.timer(ms(t, 2000)), None);
        assert_eq!(k.down(ms(t, 5000)), Some(Act::Stop));
        assert_eq!(k.up(ms(t, 5100)), None);
        assert_eq!(k.phase(), Phase::Idle);
    }

    #[test]
    fn isolated_tap_is_dropped() {
        let (mut k, t) = key();
        k.down(t);
        assert_eq!(k.up(ms(t, 120)), None);
        assert_eq!(k.timer(ms(t, 400)), None);
        assert_eq!(k.timer(ms(t, 470)), Some(Act::Cancel));
        assert_eq!(k.phase(), Phase::Idle);
        // un appui suivant, bien après, est une nouvelle prise
        assert_eq!(k.down(ms(t, 3000)), Some(Act::Start));
    }

    #[test]
    fn fn_space_and_combos_cancel() {
        let (mut k, t) = key();
        k.down(t);
        assert_eq!(k.space(), Some(Act::Cancel));
        assert_eq!(k.up(ms(t, 200)), None);
        assert_eq!(k.phase(), Phase::Idle);
        k.down(ms(t, 1000));
        assert_eq!(k.combo(), Some(Act::Cancel));
        assert_eq!(k.up(ms(t, 1100)), None);
        assert_eq!(k.phase(), Phase::Idle);
    }

    /// Fil principal ralenti : la minuterie confirme un maintien avant que le relâchement
    /// (déjà dans la file, daté de 100 ms) soit traité.
    #[test]
    fn late_release_after_hold_timer_is_still_a_tap() {
        let (mut k, t) = key();
        k.down(t);
        assert_eq!(k.timer(ms(t, 600)), Some(Act::ConfirmHold));
        assert_eq!(k.up(ms(t, 100)), Some(Act::Unhold));
        assert_eq!(k.down(ms(t, 300)), Some(Act::HandsFree));
    }

    /// La minuterie abandonne l'attente alors que le second appui (daté de 300 ms) attendait.
    #[test]
    fn late_second_press_after_wait_timer_is_still_a_double_tap() {
        let (mut k, t) = key();
        k.down(t);
        k.up(ms(t, 100));
        assert_eq!(k.timer(ms(t, 900)), Some(Act::Cancel));
        assert_eq!(k.down(ms(t, 300)), Some(Act::StartHandsFree));
        assert_eq!(k.down(ms(t, 4000)), Some(Act::Stop));
    }

    /// Tout arrive en bloc après un long blocage : appui, relâchement, second appui.
    #[test]
    fn burst_after_stall_is_a_double_tap() {
        let (mut k, t) = key();
        k.down(t);
        assert_eq!(k.timer(ms(t, 1000)), Some(Act::ConfirmHold));
        assert_eq!(k.up(ms(t, 90)), Some(Act::Unhold));
        assert_eq!(k.down(ms(t, 250)), Some(Act::HandsFree));
    }

    /// Second appui bien après l'échéance, minuterie en retard : c'est une nouvelle prise.
    #[test]
    fn press_after_deadline_without_timer_is_a_new_take() {
        let (mut k, t) = key();
        k.down(t);
        k.up(ms(t, 100));
        assert_eq!(k.down(ms(t, 900)), Some(Act::Restart));
        assert_eq!(k.timer(ms(t, 1200)), Some(Act::ConfirmHold));
        assert_eq!(k.up(ms(t, 3000)), Some(Act::Stop));
    }

    /// Un appui isolé abandonné ne transforme pas un appui ultérieur en double appui.
    #[test]
    fn late_window_does_not_leak() {
        let (mut k, t) = key();
        k.down(t);
        k.up(ms(t, 100));
        k.timer(ms(t, 460));
        assert_eq!(k.down(ms(t, 2000)), Some(Act::Start));
        assert_eq!(k.up(ms(t, 2100)), None);
        assert_eq!(k.timer(ms(t, 2500)), Some(Act::Cancel));
    }

    #[test]
    fn reset_and_consume() {
        let (mut k, t) = key();
        k.down(t);
        k.up(ms(t, 100));
        k.timer(ms(t, 460));
        k.reset();
        assert_eq!(k.down(ms(t, 300)), Some(Act::Start), "reset efface l'attente abandonnée");
        k.consume();
        assert!(k.at_rest());
        assert_eq!(k.up(ms(t, 400)), None);
        assert_eq!(k.phase(), Phase::Idle);
    }
}
