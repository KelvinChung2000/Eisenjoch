module \$flip_flop #(
	parameter START = 0, FALLING = 0, ASYNC = 0, RESET = 0
) (
	input CLK, EN, RST, D,
	output Q
);
	generate
		case ({FALLING != 0, ASYNC != 0, RESET != 0})
			3'b000: FDRE #(.INIT(START)) _TECHMAP_REPLACE_ (.C(CLK), .CE(EN), .R(RST), .D(D), .Q(Q));
			3'b001: FDSE #(.INIT(START)) _TECHMAP_REPLACE_ (.C(CLK), .CE(EN), .S(RST), .D(D), .Q(Q));
			3'b010: FDCE #(.INIT(START)) _TECHMAP_REPLACE_ (.C(CLK), .CE(EN), .CLR(RST), .D(D), .Q(Q));
			3'b011: FDPE #(.INIT(START)) _TECHMAP_REPLACE_ (.C(CLK), .CE(EN), .PRE(RST), .D(D), .Q(Q));
			3'b100: FDRE_1 #(.INIT(START)) _TECHMAP_REPLACE_ (.C(CLK), .CE(EN), .R(RST), .D(D), .Q(Q));
			3'b101: FDSE_1 #(.INIT(START)) _TECHMAP_REPLACE_ (.C(CLK), .CE(EN), .S(RST), .D(D), .Q(Q));
			3'b110: FDCE_1 #(.INIT(START)) _TECHMAP_REPLACE_ (.C(CLK), .CE(EN), .CLR(RST), .D(D), .Q(Q));
			3'b111: FDPE_1 #(.INIT(START)) _TECHMAP_REPLACE_ (.C(CLK), .CE(EN), .PRE(RST), .D(D), .Q(Q));
		endcase
	endgenerate
endmodule
