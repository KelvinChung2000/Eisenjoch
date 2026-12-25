module \$flip_flop #(
	parameter RESET = 0,
	parameter _TECHMAP_CONSTMSK_EN_ = 0, _TECHMAP_CONSTVAL_EN_ = 0,
	parameter _TECHMAP_CONSTMSK_RST_ = 0, _TECHMAP_CONSTVAL_RST_ = 0
) (
	input CLK, EN, RST, D,
	output Q
);
	localparam ENABLED = _TECHMAP_CONSTMSK_EN_ && _TECHMAP_CONSTVAL_EN_;
	localparam NO_RESET = _TECHMAP_CONSTMSK_RST_ && !_TECHMAP_CONSTVAL_RST_;
	generate
		if (NO_RESET && ENABLED)
			LUTFF _TECHMAP_REPLACE_ (.CLK(CLK), .D(D), .O(Q));
		else if (NO_RESET)
			LUTFF_E _TECHMAP_REPLACE_ (.CLK(CLK), .E(EN), .D(D), .O(Q));
		else if (ENABLED && RESET)
			LUTFF_SS _TECHMAP_REPLACE_ (.CLK(CLK), .S(RST), .D(D), .O(Q));
		else if (ENABLED)
			LUTFF_SR _TECHMAP_REPLACE_ (.CLK(CLK), .R(RST), .D(D), .O(Q));
		else if (RESET)
			LUTFF_ESS _TECHMAP_REPLACE_ (.CLK(CLK), .E(EN), .S(RST), .D(D), .O(Q));
		else
			LUTFF_ESR _TECHMAP_REPLACE_ (.CLK(CLK), .E(EN), .R(RST), .D(D), .O(Q));
	endgenerate
endmodule
