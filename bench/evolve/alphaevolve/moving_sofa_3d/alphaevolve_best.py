import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
import scipy
import scipy.linalg as la
from scipy import integrate, optimize


# --- notebook cell 27 ---
def search_for_best_path_3d(
    initial_path_guess: List[List[float]],
) -> Tuple[List[List[float]], float, float, float]:
  """Searches for the best path using a simple randomized greedy search."""
  # Initialize current 'final' evaluation parameters which will be optimized
  # These are the parameters that will be returned alongside the best_path
  current_final_grid_fineness = 0.005
  current_final_translation_tol = 0.005
  current_final_rotation_tol = 0.05

  # If the initial guess is empty or trivial, provide a more informed starting path
  # This path is designed to navigate the known corridor geometry:
  # -X to +Y turn, then +Y to +Z turn, ending with yaw 0, pitch 90 degrees
  if not initial_path_guess or (len(initial_path_guess) == 1 and all(p == 0 for p in initial_path_guess[0])):
      # Sensible default path based on corridor structure and implied start/end poses:
      # Start: [-3.1, 0, 0, 0, 0, 0] (implicit)
      # End: [0.5, 3.0, 5.0, 0, 90, 0] (implicit)
      informed_initial_path = [
          # --- Straight X segment ---
          [-2.0, 0.0, 0.0, 0.0, 0.0, 0.0],
          [-1.0, 0.0, 0.0, 0.0, 0.0, 0.0],

          # --- First Turn (X to Y) - Yaw around Z ---
          # Sofa starts at yaw 0, needs to end at yaw 90. Center moves from (-X,0,0) to (0,+Y,0).
          # Inner corner is (0,0,0). Sofa center needs to be on positive side of corridor to clear inner wall.
          [-0.5, 0.0, 0.0, 0.0, 0.0, 0.0],   # Approaching corner
          [-0.2, 0.2, 0.0, 45.0, 0.0, 0.0],  # Mid-turn, moving diagonally outwards from inner corner
          [0.0, 0.5, 0.0, 90.0, 0.0, 0.0],   # Completed yaw, aligned with Y-axis, into Y corridor.

          # --- Straight Y segment ---
          [0.0, 1.0, 0.0, 90.0, 0.0, 0.0],
          [0.0, 2.0, 0.0, 90.0, 0.0, 0.0],

          # --- Second Turn (Y to Z) - Pitch around X, then Yaw around Z ---
          # Sofa starts at yaw 90, pitch 0. Needs to end at yaw 0, pitch 90.
          # The turn happens around Y=2.5, Z=0. Adjust Y slightly back to 2.4 for more XZ clearance.
          [0.0, 2.4, 0.0, 90.0, 0.0, 0.0],    # Approaching corner, Y slightly less than 2.5 for clearance.
          [0.1, 2.4, 0.1, 90.0, 30.0, 0.0],   # Start pitch. Slightly move X for clearance during rotation.
          [0.1, 2.4, 0.2, 90.0, 60.0, 0.0],   # More pitch.
          [0.1, 2.4, 0.3, 90.0, 90.0, 0.0],   # Full pitch (sofa upright). Yaw still 90.
          [0.1, 2.4, 0.4, 60.0, 90.0, 0.0],   # Start re-yawing from 90 to 0.
          [0.1, 2.4, 0.5, 30.0, 90.0, 0.0],   # More re-yawing.
          [0.1, 2.4, 0.6, 0.0, 90.0, 0.0],    # Yaw completed (now 0). Sofa is at [0.1, 2.4, 0.6] orient [0, 90, 0].
          [0.0, 2.5, 1.0, 0.0, 90.0, 0.0],    # Move into Z corridor, center Y back to 2.5, X back to 0.0

          # --- Straight Z segment & final approach ---
          [0.0, 2.8, 2.0, 0.0, 90.0, 0.0],
          [0.0, 3.0, 3.0, 0.0, 90.0, 0.0],
          [0.0, 3.0, 4.0, 0.0, 90.0, 0.0], # Closer to end point
      ]
      initial_path_guess = informed_initial_path

  # Best 'final' evaluation parameters found so far, coupled with best_path
  best_grid_fineness = current_final_grid_fineness
  best_translation_tol = current_final_translation_tol
  best_rotation_tol = current_final_rotation_tol

  # Initial values for search parameters (these will anneal to become finer)
  initial_search_grid_fineness = 0.02
  initial_search_translation_tol = 0.02
  initial_search_rotation_tol = 0.2

  # Minimum values for search parameters (they anneal towards these values)
  # These are chosen to be somewhat finer than initial_search_params but not as fine as the tightest possible final params.
  MIN_SEARCH_GRID_FINENESS = 0.002 # Finer minimum search grid fineness
  MIN_SEARCH_TRANSLATION_TOL = 0.002 # Finer minimum search translation tolerance
  MIN_SEARCH_ROTATION_TOL = 0.02 # Finer minimum search rotation tolerance

  # Initial mutation scales for path parameters
  initial_mutation_scale_translation = 0.02 # Increased for broader early exploration
  initial_mutation_scale_rotation = 2.0   # Increased for broader early exploration

  # Initial mutation scales for 'final' evaluation parameters (these will also anneal)
  initial_mutation_scale_gf = 0.004 # Grid fineness (e.g., +/- 0.001 per step) - Increased for broader early exploration
  initial_mutation_scale_tt = 0.004 # Translation tolerance - Increased
  initial_mutation_scale_rt = 0.04  # Rotation tolerance (degrees) - Increased

  # Bounds for 'final' evaluation parameters, these define the search space for the returned parameters
  MIN_GF, MAX_GF = 0.001, 0.01    # Grid fineness bounds (tightened MAX)
  MIN_TT, MAX_TT = 0.001, 0.01    # Translation tolerance bounds (tightened MAX)
  MIN_RT, MAX_RT = 0.01, 0.1     # Rotation tolerance bounds (tightened MAX)

  # Simulated Annealing parameters
  initial_temperature = 0.08 # Increased slightly to allow more acceptance of worse moves early on

  # Total search time
  total_search_time = 5000 # seconds as per problem statement

  best_path = copy.deepcopy(initial_path_guess)
  curr_path = copy.deepcopy(initial_path_guess)

  start_time = time.time()
  eval_count = 0

  def _clip_score(score, label):
      if np.isnan(score) or score < 0:
          logging.warning(f'Initial path yielded invalid {label} score ({score:.4f}). Resetting score to -1.0.')
          return -1.0
      return score

  # Initialize scores using the initial 'current_final' parameters for the overall best score
  # and the initial 'search' parameters for the current candidate score.
  overall_best_final_score = _clip_score(compute_score(best_path,
                                                       grid_fineness=best_grid_fineness,
                                                       translation_tol=best_translation_tol,
                                                       rotation_tol=best_rotation_tol), "final")
  current_candidate_search_score = _clip_score(compute_score(curr_path,
                                                             grid_fineness=initial_search_grid_fineness,
                                                             translation_tol=initial_search_translation_tol,
                                                             rotation_tol=initial_search_rotation_tol), "search")


  logging.info(f'Initial Overall Best Final Score: {overall_best_final_score:.4f}')
  logging.info(f'Initial Current Candidate Search Score: {current_candidate_search_score:.4f}')

  last_final_evaluation_time = time.time() # Track time of last final evaluation

  while time.time() - start_time < total_search_time:
    time_elapsed = time.time() - start_time
    progress_ratio = time_elapsed / total_search_time

    # Anneal mutation scales for path parameters (linear decay)
    current_mutation_scale_translation = initial_mutation_scale_translation * (1 - progress_ratio)
    current_mutation_scale_rotation = initial_mutation_scale_rotation * (1 - progress_ratio)

    # Anneal mutation scales for 'final' evaluation parameters (linear decay)
    current_mutation_scale_gf = initial_mutation_scale_gf * (1 - progress_ratio)
    current_mutation_scale_tt = initial_mutation_scale_tt * (1 - progress_ratio)
    current_mutation_scale_rt = initial_mutation_scale_rt * (1 - progress_ratio)

    # Anneal search parameters towards finer values (linear decay towards min values)
    current_search_grid_fineness = max(MIN_SEARCH_GRID_FINENESS, initial_search_grid_fineness * (1 - progress_ratio))
    current_search_translation_tol = max(MIN_SEARCH_TRANSLATION_TOL, initial_search_translation_tol * (1 - progress_ratio))
    current_search_rotation_tol = max(MIN_SEARCH_ROTATION_TOL, initial_search_rotation_tol * (1 - progress_ratio))

    # Calculate current temperature for Simulated Annealing (linear cooling)
    current_temperature = initial_temperature * (1 - progress_ratio)
    current_temperature = max(current_temperature, 1e-6) # Clamp to a small positive value

    # Store state before potential mutation for easy reversion if the new state isn't accepted
    # The state now includes both the path and the current_final_params being optimized
    original_curr_path_copy = copy.deepcopy(curr_path)
    original_current_final_params_copy = [current_final_grid_fineness, current_final_translation_tol, current_final_rotation_tol]

    mutation_successful_attempt = False
    log_label = "Unknown"

    mutation_type_rand = np.random.rand()

    if mutation_type_rand < 0.55: # Perturb existing pose (55% chance) - Slightly reduced
        random_index = np.random.randint(0, len(curr_path))
        dim_to_mutate = np.random.randint(0, 6)

        if dim_to_mutate < 3:  # Translation (x, y, z)
            mutation = np.random.uniform(-current_mutation_scale_translation, current_mutation_scale_translation)
        else:  # Rotation (yaw, pitch, roll)
            mutation = np.random.uniform(-current_mutation_scale_rotation, current_mutation_scale_rotation)

        curr_path[random_index][dim_to_mutate] += mutation
        mutation_successful_attempt = True
        log_label = "Perturbed Pose"

    elif mutation_type_rand < 0.78: # Add an interpolated pose (23% chance: 0.55 to 0.78) - Slightly increased
        if len(curr_path) > 1 and len(curr_path) < 40:
            idx_to_insert = np.random.randint(0, len(curr_path) - 1)
            p1 = curr_path[idx_to_insert]
            p2 = curr_path[idx_to_insert + 1]

            new_pos = [(p1[i] + p2[i]) / 2 for i in range(3)]
            new_angles = []
            for i in range(3, 6):
                angle1 = p1[i]
                angle2 = p2[i]
                # Yaw: handle wrap-around for interpolation (shortest path on a circle)
                if i == 3:
                    diff = (angle2 - angle1 + 180) % 360 - 180
                    avg_angle = angle1 + diff / 2
                else: # Pitch, Roll (simple average is fine)
                    avg_angle = (angle1 + angle2) / 2
                new_angles.append(avg_angle)

            new_pose = new_pos + new_angles
            curr_path.insert(idx_to_insert + 1, new_pose)
            mutation_successful_attempt = True
            log_label = "Added Pose"

    elif mutation_type_rand < 0.83: # Remove a pose (5% chance: 0.78 to 0.83) - Same
        if len(curr_path) > 2:
            idx_to_remove = np.random.randint(1, len(curr_path) - 1)
            curr_path.pop(idx_to_remove)
            mutation_successful_attempt = True
            log_label = "Removed Pose"

    else: # Perturb 'final' evaluation parameters (17% chance: 0.83 to 1.0) - Slightly increased
        param_to_mutate_idx = np.random.randint(0, 3) # 0: grid_fineness, 1: translation_tol, 2: rotation_tol

        if param_to_mutate_idx == 0: # grid_fineness
            mutation = np.random.uniform(-current_mutation_scale_gf, current_mutation_scale_gf)
            current_final_grid_fineness = np.clip(current_final_grid_fineness + mutation, MIN_GF, MAX_GF)
            log_label = f"Perturbed Final GF ({current_final_grid_fineness:.4f})"
        elif param_to_mutate_idx == 1: # translation_tol
            mutation = np.random.uniform(-current_mutation_scale_tt, current_mutation_scale_tt)
            current_final_translation_tol = np.clip(current_final_translation_tol + mutation, MIN_TT, MAX_TT)
            log_label = f"Perturbed Final TT ({current_final_translation_tol:.4f})"
        else: # rotation_tol
            mutation = np.random.uniform(-current_mutation_scale_rt, current_mutation_scale_rt)
            current_final_rotation_tol = np.clip(current_final_rotation_tol + mutation, MIN_RT, MAX_RT)
            log_label = f"Perturbed Final RT ({current_final_rotation_tol:.4f})"

        mutation_successful_attempt = True # A parameter mutation is always an attempted mutation

    # --- Evaluate the mutated state and accept/revert ---
    if mutation_successful_attempt:
        # Evaluate using the current search parameters (which are annealing to become finer)
        new_search_score = compute_score(curr_path,
                                         grid_fineness=current_search_grid_fineness,
                                         translation_tol=current_search_translation_tol,
                                         rotation_tol=current_search_rotation_tol)
        eval_count += 1

        # Simulated Annealing acceptance criterion
        if new_search_score < 0: # Always reject invalid paths (e.g., resulting in NaN or negative score from compute_score)
            acceptance_prob = -1.0 # Ensures rejection when compared to np.random.rand()
        elif new_search_score > current_candidate_search_score:
            acceptance_prob = 1.0 # Always accept better paths
        else:
            # Calculate acceptance probability for worse paths using Metropolis criterion
            # current_temperature is clamped to a small positive value to avoid division by zero or very large exponents
            acceptance_prob = np.exp((new_search_score - current_candidate_search_score) / current_temperature)

        if np.random.rand() < acceptance_prob:
            # Accept the new path (even if worse in terms of search score for exploration)
            current_candidate_search_score = new_search_score

            # Always check if the accepted path is the best *overall* in terms of final score
            # This evaluation is still expensive, but crucial for tracking the true best.
            # The following block was a duplicate of the previous simulated annealing acceptance logic.
            # Removing redundant acceptance check to avoid incorrect state updates and improve efficiency.

            # Now, evaluate this accepted state with its associated 'final' parameters.
            # This is the score that counts for overall best.
            current_path_final_score = compute_score(curr_path,
                                                     grid_fineness=current_final_grid_fineness,
                                                     translation_tol=current_final_translation_tol,
                                                     rotation_tol=current_final_rotation_tol)
            eval_count += 1 # Count this expensive evaluation

            if current_path_final_score >= 0 and current_path_final_score > overall_best_final_score:
                # Found a new overall best combination of path and final parameters
                overall_best_final_score = current_path_final_score
                best_path = copy.deepcopy(curr_path)
                best_grid_fineness = current_final_grid_fineness
                best_translation_tol = current_final_translation_tol
                best_rotation_tol = current_final_rotation_tol
                logging.info(f'======> Overall Final Score Improved ({log_label}): {overall_best_final_score:.4f} (Eval {eval_count}) Path Len: {len(best_path)} GF: {best_grid_fineness:.4f} TT: {best_translation_tol:.4f} RT: {best_rotation_tol:.4f}')
        else:
            # Revert to original state if the mutation was not accepted
            curr_path = original_curr_path_copy
            current_final_grid_fineness = original_current_final_params_copy[0]
            current_final_translation_tol = original_current_final_params_copy[1]
            current_final_rotation_tol = original_current_final_params_copy[2]

    # Random reset to the overall_best_path and its associated final parameters.
    # This reset helps explore from a previously good configuration and prevents getting stuck.
    if np.random.rand() < 0.10:  # 10% chance to reset to best_path after any mutation attempt
        curr_path = copy.deepcopy(best_path)
        current_final_grid_fineness = best_grid_fineness
        current_final_translation_tol = best_translation_tol
        current_final_rotation_tol = best_rotation_tol
        # Update current_candidate_search_score as curr_path has changed
        # This evaluation uses the current search parameters (which are annealing)
        current_candidate_search_score = compute_score(curr_path,
                                                       grid_fineness=current_search_grid_fineness,
                                                       translation_tol=current_search_translation_tol,
                                                       rotation_tol=current_search_rotation_tol)
        eval_count += 1 # Count this evaluation too


  logging.info('Search finished. Final Overall Best Final Score: %f', overall_best_final_score)
  logging.info('Total Evaluations: %r', eval_count)
  logging.info('Best Path Length: %d', len(best_path))
  logging.info(f'Best Final Parameters: GF={best_grid_fineness:.4f}, TT={best_translation_tol:.4f}, RT={best_rotation_tol:.4f}')
  logging.info('Best Path (truncated for log): %r', best_path[:3] + ['...'] + best_path[-3:] if len(best_path) > 6 else best_path)

  # Return the best path found and the specific set of evaluation settings
  # that produced the highest score for that path.
  return best_path, best_grid_fineness, best_translation_tol, best_rotation_tol
