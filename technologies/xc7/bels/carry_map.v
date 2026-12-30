/// A LUT of the slice drives each S pin. A constant S takes a LUT without inputs.
/// CYINIT and DI0 share a pin of the slice, so a carry-in from a net starts one CARRY4 before.
module CARRY4 (output [3:0] CO, O, input CI, CYINIT, input [3:0] DI, S);
	parameter _TECHMAP_CONSTMSK_CI_ = 1'b0;
	parameter _TECHMAP_CONSTVAL_CI_ = 1'b0;
	parameter _TECHMAP_CONSTMSK_CYINIT_ = 1'b0;
	parameter _TECHMAP_CONSTVAL_CYINIT_ = 1'b0;
	parameter [3:0] _TECHMAP_CONSTMSK_S_ = 4'b0;
	parameter [3:0] _TECHMAP_CONSTVAL_S_ = 4'b0;
	localparam CHAINED = _TECHMAP_CONSTMSK_CI_ === 1'b0;
	localparam FROM_NET = _TECHMAP_CONSTMSK_CYINIT_ === 1'b0;
	localparam START = _TECHMAP_CONSTVAL_CI_ === 1'b1 || _TECHMAP_CONSTVAL_CYINIT_ === 1'b1;
	wire [3:0] propagate;
	wire start;
	wire _TECHMAP_FAIL_ = CHAINED && (FROM_NET || START);
	genvar at;
	generate
		for (at = 0; at < 4; at = at + 1) begin : places
			if (_TECHMAP_CONSTMSK_S_[at] === 1'b1)
				SLICE_LUTX #(.INIT(_TECHMAP_CONSTVAL_S_[at])) lut (.O6(propagate[at]));
			else
				(* FEED_THROUGH *) SLICE_LUTX #(.INIT(2'b10)) through (.O6(propagate[at]), .A1(S[at]));
		end
		if (!CHAINED && FROM_NET) begin : first
			wire zero;
			SLICE_LUTX #(.INIT(1'b0)) lut (.O6(zero));
			(* BEL_TYPES = "CARRY4" *) CARRY4_BEL #(.PRECYINIT("GND")) carry (.DI3(CYINIT), .S3(zero), .CO3(start));
		end
		if (CHAINED || FROM_NET)
			(* BEL_TYPES = "CARRY4" *)
			CARRY4_BEL #(.PRECYINIT("CIN")) _TECHMAP_REPLACE_ (
				.CIN(CHAINED ? CI : start),
				.DI0(DI[0]), .DI1(DI[1]), .DI2(DI[2]), .DI3(DI[3]),
				.S0(propagate[0]), .S1(propagate[1]), .S2(propagate[2]), .S3(propagate[3]),
				.O0(O[0]), .O1(O[1]), .O2(O[2]), .O3(O[3]),
				.CO0(CO[0]), .CO1(CO[1]), .CO2(CO[2]), .CO3(CO[3])
			);
		else
			(* BEL_TYPES = "CARRY4" *)
			CARRY4_BEL #(.PRECYINIT(START ? "VCC" : "GND")) _TECHMAP_REPLACE_ (
				.DI0(DI[0]), .DI1(DI[1]), .DI2(DI[2]), .DI3(DI[3]),
				.S0(propagate[0]), .S1(propagate[1]), .S2(propagate[2]), .S3(propagate[3]),
				.O0(O[0]), .O1(O[1]), .O2(O[2]), .O3(O[3]),
				.CO0(CO[0]), .CO1(CO[1]), .CO2(CO[2]), .CO3(CO[3])
			);
	endgenerate
endmodule
